-- Swarmplay connection, prebuffering, stream-drop reconnect, and debug telemetry script for mpv.
-- Polls Outpace's /streams/ace/<id>/status (or compat stat_url) asynchronously (through the
-- launcher's status relay, or `curl` as the fallback),
-- renders an ASS OSD status/retry overlay, keeps mpv open across temporary EOF drops
-- to retry playback, and emits 10s diagnostic stats in --debug mode.

local mp = require("mp")
local options = require("mp.options")
local utils = require("mp.utils")

local opts = {
    status_url = "",
    health_url = "",
    reopen_url = "",
    prebuffer_ms = 30000,
    api_mode = "native",
    debug = 0,
    reconnect_timeout_secs = 180,
    -- How long to wait while the engine reports `stalled` (no new media at all) before giving up.
    source_stall_timeout_secs = 600,
    stall_reopen_secs = 20,
    retry_interval_secs = 4.0,
    poll_interval_secs = 1.0,
    -- 1 = window opened without a link: wait for a pasted / dropped link.
    idle = 0,
    -- 1 = launcher actions go to the waiting launcher over IPC (sandboxed mpv, see
    -- src/player/launcher_bridge.rs) instead of starting SWARMPLAY_LAUNCHER here.
    launcher_bridge = 0,
    -- 1 = the launcher answers engine requests over IPC (src/player/status_relay.rs).
    status_relay = 0,
}
options.read_options(opts, "swarmplay")

local IDLE_MODE = (tonumber(opts.idle) or 0) == 1

-- Not launched by Swarmplay (no engine URLs and not waiting for a link): stay out of the way.
if not IDLE_MODE and (not opts.status_url or opts.status_url == "")
    and (not opts.reopen_url or opts.reopen_url == "") then
    return
end

-- ---------------------------------------------------------------------------------------------
-- Remembered volume and mute (self-contained section).
-- The launcher validates the saved file and starts mpv with --volume/--mute (src/player/
-- audio_state.rs); this section only writes the state back when it changes: at most once per
-- second, plus once on shutdown. Temp file + rename; any failure is ignored.
-- ---------------------------------------------------------------------------------------------
do
    local state_file = os.getenv("SWARMPLAY_AUDIO_STATE_FILE") or ""
    if state_file ~= "" then
        local cur_volume, cur_mute = nil, nil
        local last_saved = nil
        local timer = nil

        local function snapshot()
            if cur_volume == nil or cur_mute == nil then
                return nil
            end
            return string.format("volume=%.2f\nmute=%s\n", cur_volume, cur_mute and "yes" or "no")
        end

        local function save_state()
            if timer then
                timer:kill()
                timer = nil
            end
            local text = snapshot()
            if not text or text == last_saved then
                return
            end
            local tmp = state_file .. ".tmp"
            local f = io.open(tmp, "wb")
            if not f then
                mp.msg.debug("audio state: cannot write " .. tmp)
                return
            end
            local ok = f:write(text)
            f:close()
            if not ok then
                os.remove(tmp)
                return
            end
            -- Windows' rename() refuses to replace an existing file.
            if not os.rename(tmp, state_file) then
                os.remove(state_file)
                if not os.rename(tmp, state_file) then
                    os.remove(tmp)
                    return
                end
            end
            last_saved = text
        end

        local function schedule_save()
            if not timer and snapshot() ~= last_saved then
                timer = mp.add_timeout(1.0, save_state)
            end
        end

        mp.observe_property("volume", "number", function(_, value)
            if value ~= nil then
                local first = cur_volume == nil
                cur_volume = value
                if first and cur_mute ~= nil then last_saved = snapshot() end
                if not first then schedule_save() end
            end
        end)
        mp.observe_property("mute", "bool", function(_, value)
            if value ~= nil then
                local first = cur_mute == nil
                cur_mute = value
                if first and cur_volume ~= nil then last_saved = snapshot() end
                if not first then schedule_save() end
            end
        end)
        mp.register_event("shutdown", save_state)
    end
end

-- Set by the launcher for every Swarmplay window (see run_player_window in src/main.rs).
local LAUNCHER = os.getenv("SWARMPLAY_LAUNCHER") or ""
-- Set when mpv runs sandboxed (Flatpak io.mpv.Mpv). Launcher actions then run inside the
-- sandbox, where the desktop's link handler settings are not reachable, so link handling is
-- hidden from the menu (the first-run question and `swarmplay --register` run on the host).
-- With the launcher bridge every action runs on the host, so nothing has to be hidden.
local BRIDGE = (tonumber(opts.launcher_bridge) or 0) == 1
local SANDBOXED = (os.getenv("SWARMPLAY_MPV_SANDBOX") or "") ~= "" and not BRIDGE
local APP_VERSION = os.getenv("SWARMPLAY_VERSION") or ""
local UI_LANG = (os.getenv("SWARMPLAY_UI_LANG") == "ru") and "ru" or "en"

-- Texts of the window and the status overlay. English is the fallback.
local TEXTS = {
    en = {
        idle_title = "Paste a stream link or ID",
        idle_hint = "Ctrl+V, drag it into this window, or click a stream link in your browser",
        paste_button = "Paste",
        menu_paste = "Paste link or ID",
        paste_hint = "Ctrl+V",
        paste_empty = "The clipboard has no text to open.",
        link_invalid = "That is not a stream link: %s",
        opening = "Opening the link...",
        no_launcher = "Cannot open links from this window (Swarmplay launcher not found).",
        menu_title = "Swarmplay",
        link_handling = "Link handling",
        state_on = "on",
        state_off = "off",
        state_other_copy = "off (another Swarmplay copy)",
        state_other_app = "off (another program)",
        state_unsupported = "not available",
        state_checking = "checking...",
        links_on = "Link handling is on: stream links now open in Swarmplay.",
        links_off = "Link handling is off.",
        links_failed = "Could not change link handling.",
        check_updates = "Check for updates",
        updates_checking = "Checking for updates...",
        updates_latest = "You have the latest version of Swarmplay.",
        updates_available = "Swarmplay %s is available. Opening the download page...",
        updates_failed = "Could not check for updates (%s).",
        open_logs = "Open logs folder",
        about = "About",
        about_text = "Swarmplay %s\n"
            .. "Open-source player for public P2P live streams (MIT license).\n"
            .. "Engine: Outpace. Player: mpv with uosc.\n"
            .. "https://github.com/PavluntiyJ/swarmplay",
        -- Status overlay.
        connecting = "Connecting...",
        reconnecting = "Reconnecting...",
        waiting_data = "Stream interrupted, waiting for data... %d s,",
        waiting_source = "The stream stopped sending data, waiting for it to resume... %d s,",
        peers = "peers: %d",
        buffer = "buffer: %d%%",
        interrupted_retrying = "Stream interrupted (%s) Retrying...",
        retry_hint = "Press R or click [ Retry ] to reconnect.",
        retry_button = "Retry",
        err_timeout = "Stream timed out while waiting for data.",
        err_reconnect_timeout = "Stream interrupted (reconnect timeout).",
        err_source_stalled = "The stream stopped sending data and did not resume.",
        err_session_closed = "Stream session closed and did not recover.",
        err_engine_start = "Engine failed to start.",
        err_engine_stream = "Engine failed to start the stream.",
        err_engine_gone = "The engine stopped.",
        err_engine_gone_local = "The engine for this local file stopped. Open the file again.",
        engine_restarting = "Restarting the engine...",
        err_no_peers = "No peers found for this stream.",
        err_unavailable = "Stream not found or unavailable.",
        err_protected = "Encrypted or restricted streams are not supported.",
        err_network = "Network or catalog error. Check your connection.",
        err_capacity = "Engine is busy. Please retry.",
        err_no_space = "Not enough free disk space.",
    },
    ru = {
        idle_title = "Вставьте ссылку или ID трансляции",
        idle_hint = "Ctrl+V, перетащите в окно или нажмите на ссылку в браузере",
        paste_button = "Вставить",
        menu_paste = "Вставить ссылку или ID",
        paste_hint = "Ctrl+V",
        paste_empty = "В буфере обмена нет текста.",
        link_invalid = "Это не ссылка на трансляцию: %s",
        opening = "Открываю ссылку...",
        no_launcher = "Не удаётся открыть ссылку из этого окна (не найдена программа Swarmplay).",
        menu_title = "Swarmplay",
        link_handling = "Обработка ссылок",
        state_on = "вкл.",
        state_off = "выкл.",
        state_other_copy = "выкл. (другая копия Swarmplay)",
        state_other_app = "выкл. (другая программа)",
        state_unsupported = "недоступно",
        state_checking = "проверка...",
        links_on = "Обработка ссылок включена: ссылки на трансляции открываются в Swarmplay.",
        links_off = "Обработка ссылок выключена.",
        links_failed = "Не удалось изменить обработку ссылок.",
        check_updates = "Проверить обновления",
        updates_checking = "Проверяю обновления...",
        updates_latest = "У вас последняя версия Swarmplay.",
        updates_available = "Доступна версия Swarmplay %s. Открываю страницу загрузки...",
        updates_failed = "Не удалось проверить обновления (%s).",
        open_logs = "Открыть папку с журналами",
        about = "О программе",
        about_text = "Swarmplay %s\n"
            .. "Плеер с открытым исходным кодом для публичных P2P-трансляций (лицензия MIT).\n"
            .. "Движок: Outpace. Плеер: mpv и uosc.\n"
            .. "https://github.com/PavluntiyJ/swarmplay",
        connecting = "Подключение...",
        reconnecting = "Переподключение...",
        waiting_data = "Трансляция прервалась, жду данные... %d с,",
        waiting_source = "Трансляция стоит, жду, когда снова пойдут данные... %d с,",
        peers = "пиров: %d",
        buffer = "буфер: %d%%",
        interrupted_retrying = "Трансляция прервалась (%s) Пробую снова...",
        retry_hint = "Нажмите R или кнопку [ Повторить ], чтобы переподключиться.",
        retry_button = "Повторить",
        err_timeout = "Данные трансляции так и не пришли.",
        err_reconnect_timeout = "Трансляция прервалась и не восстановилась.",
        err_source_stalled = "Трансляция остановилась и так и не возобновилась.",
        err_session_closed = "Сеанс трансляции закрылся и не восстановился.",
        err_engine_start = "Движок не запустился.",
        err_engine_stream = "Движок не смог открыть трансляцию.",
        err_engine_gone = "Движок остановился.",
        err_engine_gone_local = "Движок для этого локального файла остановился. Откройте файл заново.",
        engine_restarting = "Перезапускаю движок...",
        err_no_peers = "Для этой трансляции не нашлось пиров.",
        err_unavailable = "Трансляция не найдена или недоступна.",
        err_protected = "Зашифрованные трансляции и трансляции с ограниченным доступом не поддерживаются.",
        err_network = "Ошибка сети или каталога. Проверьте подключение.",
        err_capacity = "Движок занят. Попробуйте ещё раз.",
        err_no_space = "Недостаточно места на диске.",
    },
}

local function tr(key)
    return (TEXTS[UI_LANG] and TEXTS[UI_LANG][key]) or TEXTS.en[key] or key
end

local function has_status_url()
    return opts.status_url ~= nil and opts.status_url ~= ""
end

-- Engine `error.code` -> text key.
local ERROR_MESSAGES = {
    no_peers = "err_no_peers",
    unresolvable = "err_unavailable",
    not_found = "err_unavailable",
    protected = "err_protected",
    network = "err_network",
    capacity = "err_capacity",
    no_space = "err_no_space",
}

-- "<label> peers: N" (plus optional extra parts), in the UI language.
local function peers_line(label, peers, extra)
    local line = label .. " " .. string.format(tr("peers"), peers)
    if extra then
        line = line .. ", " .. extra
    end
    return line
end

local FATAL_CODES = {
    protected = true,
    no_space = true,
}

local STARTUP_TIMEOUT_SECS = 30
local STATS_INTERVAL_SECS = 10.0
-- A live stream that stays `paused-for-cache` (no EOF, no new data) longer than this is
-- treated like a drop and reopened at the engine.
local STALL_REOPEN_SECS = math.max(tonumber(opts.stall_reopen_secs) or 20.0, 1.0)
local STALL_OVERLAY_SECS = 2.0

local RETRY_INTERVAL_SECS = math.max(tonumber(opts.retry_interval_secs) or 4.0, 0.2)
-- Probe rounds without any HTTP answer from the engine before it counts as gone, and how long
-- "Restarting the engine..." stays up before the retry prompt returns.
local DEAD_ROUNDS_NEEDED = 3
local RELAUNCH_WAIT_SECS = 20
local RECONNECT_TIMEOUT_SECS = math.max(tonumber(opts.reconnect_timeout_secs) or 180.0, 0.5)
local SOURCE_STALL_TIMEOUT_SECS = math.max(tonumber(opts.source_stall_timeout_secs) or 600.0, 0.5)
local POLL_INTERVAL_SECS = math.max(tonumber(opts.poll_interval_secs) or 1.0, 0.1)
local WATCHDOG_INTERVAL_SECS = (POLL_INTERVAL_SECS < 1.0) and POLL_INTERVAL_SECS or math.max(POLL_INTERVAL_SECS, 5.0)
local DEBUG_ENABLED = (tonumber(opts.debug) or 0) == 1

local overlay = mp.create_osd_overlay("ass-events")
overlay.res_x = 1280
overlay.res_y = 720

-- Retry button hit-box in virtual 1280x720 ASS coordinates (wider for the longer Russian label).
local RETRY_BTN = { x1 = 32, y1 = 84, x2 = (UI_LANG == "ru") and 272 or 212, y2 = 126 }
-- "Paste" button of the idle screen (same coordinate space), centered below the hint. The drawn
-- box and the click hit-box are this same rectangle.
local PASTE_BTN = { x1 = 520, y1 = 408, x2 = 760, y2 = 464 }
-- Idle screen layout: title, the smaller hint below it, then the button.
local IDLE_TITLE_Y = 304
local IDLE_HINT_Y = 352
local paste_bindings_active = false

local state = IDLE_MODE and "idle" or "connecting" -- "idle" | "connecting" | "playing" | "reconnecting" | "failed"
local start_time = mp.get_time()
local reconnect_started = nil
local last_reopen_at = 0
local engine_healthy = false
local saw_active_status = false
local shutting_down = false
local poll_in_flight = false
local poll_timer = nil
local stats_timer = nil
local live_timer = nil
local rebuffer_count = 0
local last_paused_for_cache = false
local last_known_peers = 0
-- The engine's own view (native `/status` `stalled`, Outpace 1.5+): the session has produced no
-- new media for a while. Reopening the stream cannot help then (the session is shared and finds
-- peers on its own), so the window waits instead. Cleared by any status without `stalled`.
local source_stalled = false
-- When the engine last switched from stalled back to delivering (mp time), or nil.
local source_resumed_at = nil
local initial_stream_url = nil
local retry_bindings_active = false
-- Engine liveness (see `fail_engine_gone`): consecutive probe rounds in which neither the
-- status request nor /healthz got any HTTP answer.
local dead_rounds = 0
local engine_gone = false
local retry_available = true
local failed_message = nil
local relaunch_timer = nil
local stall_started = nil
local stall_timer = nil
-- Start of the current visible wait (stall or reconnect), shown as "... 45 s" in the overlay.
local waiting_since = nil
-- Bumped on every stream switch so late HTTP callbacks for the previous stream are ignored.
local generation = 0
-- Timers and handles shared by the lifecycle helpers below (assigned where they are defined).
local notice_timer = nil
local stop_stall_timer
local cancel_bridge_requests
local manual_retry
-- Defined with the launcher helpers further down.
local launcher_available, start_launcher_detached
local poll_status

-- `kill()` is safe on a timer that already fired or was killed. Returns nil so callers can
-- write `timer = kill_timer(timer)`.
local function kill_timer(timer)
    if timer then
        timer:kill()
    end
    return nil
end

local function waiting_seconds()
    local since = waiting_since or reconnect_started or mp.get_time()
    return math.max(0, math.floor(mp.get_time() - since))
end

local function waiting_text()
    local key = source_stalled and "waiting_source" or "waiting_data"
    return peers_line(string.format(tr(key), waiting_seconds()), last_known_peers)
end

-- A stalled source gets the longer timeout: the engine is alive and still looking for data.
local function reconnect_timed_out()
    if not reconnect_started then
        return false
    end
    local limit = source_stalled and SOURCE_STALL_TIMEOUT_SECS or RECONNECT_TIMEOUT_SECS
    return (mp.get_time() - reconnect_started) >= limit
end

local function reconnect_timeout_message(default_key)
    return tr(source_stalled and "err_source_stalled" or default_key)
end

local function get_reopen_url()
    if opts.reopen_url and opts.reopen_url ~= "" then
        return opts.reopen_url
    end
    if initial_stream_url and initial_stream_url ~= "" then
        return initial_stream_url
    end
    return mp.get_property("path") or ""
end

-- The link that makes the launcher open this stream again (and start an engine if none runs),
-- derived from the engine URL the window plays; the launcher validates it like any link.
-- Returns `nil, true` for a stream of a local file (its engine is private to that window and
-- the file path is not known here) and `nil, false` for a URL that is not recognised.
local LOCAL_FORWARD_MARKERS = {
    "http%3a%2f%2f127.", "http%3a%2f%2flocalhost", "http%3a%2f%2f%5b",
    "http://127.", "http://localhost", "http://[",
}

local function link_from_engine_url(url)
    local path = type(url) == "string" and url:match("^http://127%.0%.0%.1:%d+(/.*)$") or nil
    if not path then
        return nil, false
    end
    local hex = path:match("^/streams/ace/(%x+)$")
    if hex and #hex == 40 then
        return "acestream://" .. hex, false
    end
    hex = path:match("^/streams/ace/ih:(%x+)$")
    if hex and #hex == 40 then
        return "acestream:?infohash=" .. hex, false
    end
    local query = path:match("^/ace/getstream%?(.+)$")
    if not query then
        return nil, false
    end
    query = query:gsub("&?format=$", "")
    if query == "" or #query > 4000 or query:find("[^%w%%%-%._~&=+:/,;@!*'()]") then
        return nil, false
    end
    local lowered = query:lower()
    for _, marker in ipairs(LOCAL_FORWARD_MARKERS) do
        if lowered:find(marker, 1, true) then
            return nil, true
        end
    end
    return "acestream:?" .. query, false
end

-- ASS has no escape for `\`: like mpv's own OSC, a zero-width no-break space (U+FEFF) after
-- it keeps `\N`, `\an` and similar sequences in the text from being read as tags.
local function ass_escape(text)
    local escaped = tostring(text)
        :gsub("\\", "\\\239\187\191")
        :gsub("{", "\\{")
        :gsub("}", "\\}")
    return escaped
end

-- Escaped text with line breaks as `\N`. A raw newline would start a new ASS event without
-- the position tags (and show up at the bottom of the window).
local function to_ass(text)
    return (ass_escape(text):gsub("\r?\n", "\\N"))
end

local function clear_overlay()
    if overlay then
        overlay:remove()
    end
end

local function show_status(text, is_error)
    if shutting_down then
        return
    end
    if state == "playing" and not is_error then
        clear_overlay()
        return
    end
    local escaped = to_ass(text)
    if is_error then
        local button_ass = ""
        if state == "failed" and retry_available then
            button_ass = string.format(
                "\n{\\an7\\pos(%d,%d)\\fs22\\bord2\\shad1\\c&H202020&\\3c&HFFFFFF&\\4c&HE0E0E0&} [ %s ] ",
                RETRY_BTN.x1,
                RETRY_BTN.y1,
                ass_escape(tr("retry_button"))
            )
        end
        overlay.data = string.format(
            "{\\an7\\pos(32,28)\\fs26\\bord2.5\\shad1\\c&H6B6BFF&\\3c&H101010&}%s%s",
            escaped,
            button_ass
        )
    else
        overlay.data = string.format(
            "{\\an7\\pos(32,28)\\fs24\\bord2\\shad1\\c&HFFFFFF&\\3c&H101010&}%s",
            escaped
        )
    end
    overlay:update()
end

local function stop_polling()
    poll_timer = kill_timer(poll_timer)
end

local function schedule_polling(interval_secs)
    stop_polling()
    poll_timer = mp.add_periodic_timer(interval_secs, function()
        poll_status()
    end)
end

local function remove_retry_bindings()
    if not retry_bindings_active then
        return
    end
    retry_bindings_active = false
    mp.remove_key_binding("swarmplay-retry-lower")
    mp.remove_key_binding("swarmplay-retry-upper")
    mp.remove_key_binding("swarmplay-retry-lower-ru")
    mp.remove_key_binding("swarmplay-retry-upper-ru")
    mp.remove_key_binding("swarmplay-retry-mouse")
end

local function remove_paste_bindings()
    if not paste_bindings_active then
        return
    end
    paste_bindings_active = false
    mp.remove_key_binding("swarmplay-paste-mouse")
end

local function map_error_code(code)
    if type(code) == "string" and ERROR_MESSAGES[code] then
        return tr(ERROR_MESSAGES[code])
    end
    return tr("err_engine_stream")
end

local function split_http_response(stdout)
    if not stdout or stdout == "" then
        return nil, nil
    end
    local cleaned = stdout:gsub("\r\n", "\n"):gsub("%s+$", "")
    local body, code_str = cleaned:match("^(.*)\n(%d%d%d)$")
    if not code_str then
        code_str = cleaned:match("^(%d%d%d)$")
        body = ""
    end
    return body or "", tonumber(code_str)
end

-- Handles of running curl commands, aborted when the stream changes or the window closes.
local curl_inflight = {}

local function run_curl_async(url, callback)
    local handle
    handle = mp.command_native_async({
        name = "subprocess",
        args = {
            "curl",
            "-sS",
            "--max-time", "2",
            -- Plain HTTP to the loopback engine only: never through a proxy from the
            -- environment (it would see unmasked stream ids), and `--` so the URL can
            -- never be read as an option. Not `--noproxy *`: curl.exe on Windows expands
            -- `*` into the file names of the working directory.
            "--proto", "=http",
            "--noproxy", "127.0.0.1",
            "-w", "\n%{http_code}",
            "--",
            url,
        },
        playback_only = false,
        capture_stdout = true,
        capture_stderr = true,
    }, function(success, result, err)
        if handle then
            curl_inflight[handle] = nil
        end
        callback(success, result, err)
    end)
    if handle then
        curl_inflight[handle] = true
    end
end

-- Status relay (src/player/status_relay.rs): the launcher that started this window answers
-- engine requests over IPC with one keep-alive connection, so no `curl` process is started
-- per poll. `curl` stays the fallback until the relay is ready or when it stops answering.
local RELAY_PROPERTY = "user-data/swarmplay/status_relay"
local RELAY_TIMEOUT_SECS = 3
local RELAY_MAX_FAILURES = 3
-- The relay connects right after mpv opens its IPC endpoint. Requests made before that wait
-- for it (released early by `observe_property`, at the latest by one deadline timer) instead
-- of starting `curl`.
local RELAY_EXPECTED = (tonumber(opts.status_relay) or 0) == 1
local RELAY_WAIT_SECS = 2
local relay_wait_until = mp.get_time() + RELAY_WAIT_SECS
local relay_failures = 0
local relay_next_id = 0
local relay_pending = {}
local relay_wait_queue = {}
local relay_wait_timer = nil

-- Reads the property itself: older mpv builds (e.g. the distribution mpv on Linux) do not
-- notify observers when a `user-data` sub-key is set over IPC, so a cached flag fed by
-- `observe_property` could stay false although the relay is connected.
local function relay_ready()
    return relay_failures < RELAY_MAX_FAILURES and mp.get_property_native(RELAY_PROPERTY) == true
end

local function send_relay_request(url, callback)
    relay_next_id = relay_next_id + 1
    local id = tostring(relay_next_id)
    relay_pending[id] = {
        callback = callback,
        timer = mp.add_timeout(RELAY_TIMEOUT_SECS, function()
            if not relay_pending[id] then
                return
            end
            relay_pending[id] = nil
            relay_failures = relay_failures + 1
            if relay_failures >= RELAY_MAX_FAILURES then
                mp.msg.warn("[status] launcher relay stopped answering; using curl")
            end
            callback(nil, nil)
        end),
    }
    mp.commandv("script-message", "swarmplay-status-request", id, url)
end

local function send_curl_request(url, callback)
    run_curl_async(url, function(success, result, _)
        if not success or not result or result.status ~= 0 then
            callback(nil, nil)
            return
        end
        local body, http_code = split_http_response(result.stdout)
        if not http_code or http_code == 0 then
            callback(nil, nil)
            return
        end
        callback(http_code, body or "")
    end)
end

local function flush_relay_wait_queue()
    relay_wait_timer = kill_timer(relay_wait_timer)
    if #relay_wait_queue == 0 then
        return
    end
    local queued = relay_wait_queue
    relay_wait_queue = {}
    local use_relay = relay_ready()
    for _, req in ipairs(queued) do
        if use_relay then
            send_relay_request(req.url, req.callback)
        else
            send_curl_request(req.url, req.callback)
        end
    end
end

if RELAY_EXPECTED then
    -- Only an early wake-up where mpv reports the change; the deadline timer covers the rest.
    mp.observe_property(RELAY_PROPERTY, "bool", function(_, ready)
        if ready == true then
            flush_relay_wait_queue()
        end
    end)
end

mp.register_script_message("swarmplay-status-reply", function(id, code, body)
    local pending = relay_pending[id]
    if not pending then
        return
    end
    relay_pending[id] = nil
    kill_timer(pending.timer)
    relay_failures = 0
    local http_code = tonumber(code)
    if not http_code or http_code == 0 then
        pending.callback(nil, nil)
    else
        pending.callback(http_code, body or "")
    end
end)

-- GET `url` from the local engine; calls `callback(http_code, body)`, or `callback(nil, nil)`
-- when the engine did not answer.
local function http_get_async(url, callback)
    if relay_ready() then
        send_relay_request(url, callback)
        return
    end
    if RELAY_EXPECTED and relay_failures == 0 then
        local remaining = relay_wait_until - mp.get_time()
        if remaining > 0 then
            relay_wait_queue[#relay_wait_queue + 1] = { url = url, callback = callback }
            if not relay_wait_timer then
                relay_wait_timer = mp.add_timeout(math.max(0.01, remaining), flush_relay_wait_queue)
            end
            return
        end
    end
    send_curl_request(url, callback)
end

-- Drops every pending engine request of the current stream: their timers are killed, late
-- relay replies find no entry, and running curl commands are aborted. Callbacks are not
-- called; callers that track an in-flight request reset it themselves.
local function cancel_stream_requests()
    for _, pending in pairs(relay_pending) do
        kill_timer(pending.timer)
    end
    relay_pending = {}
    relay_wait_timer = kill_timer(relay_wait_timer)
    relay_wait_queue = {}
    for handle in pairs(curl_inflight) do
        mp.abort_async_command(handle)
    end
    curl_inflight = {}
end

local function trigger_reopen(reason, force_now)
    if shutting_down then
        return
    end
    if source_stalled and not force_now then
        return
    end
    local now = mp.get_time()
    if not force_now and (now - last_reopen_at) < RETRY_INTERVAL_SECS then
        return
    end
    local target = get_reopen_url()
    if not target or target == "" then
        return
    end
    last_reopen_at = now
    mp.msg.info(string.format("[reconnect] reopening stream (%s)", reason))
    mp.commandv("loadfile", target, "replace")
end

local function reset_stream_state(reset_rebuffer_count)
    generation = generation + 1
    cancel_stream_requests()
    stop_stall_timer()
    remove_retry_bindings()
    notice_timer = kill_timer(notice_timer)
    reconnect_started = nil
    waiting_since = nil
    last_reopen_at = 0
    dead_rounds = 0
    engine_gone = false
    retry_available = true
    failed_message = nil
    relaunch_timer = kill_timer(relaunch_timer)
    saw_active_status = false
    source_stalled = false
    source_resumed_at = nil
    poll_in_flight = false
    last_paused_for_cache = false
    if reset_rebuffer_count then
        rebuffer_count = 0
    end
end

-- `no_retry`: nothing a retry could do (no retry hint, button or keys; Esc still works).
local function give_up(message, no_retry)
    if shutting_down or state == "failed" then
        return
    end
    state = "failed"
    failed_message = message
    retry_available = not no_retry
    stop_polling()
    stop_stall_timer()
    cancel_stream_requests()
    poll_in_flight = false
    mp.msg.warn("[reconnect] gave up; showing retry prompt: " .. tostring(message))
    if no_retry then
        show_status(message, true)
        return
    end
    show_status(message .. "\n" .. tr("retry_hint"), true)

    if not retry_bindings_active then
        retry_bindings_active = true
        mp.add_forced_key_binding("r", "swarmplay-retry-lower", function()
            manual_retry()
        end)
        mp.add_forced_key_binding("R", "swarmplay-retry-upper", function()
            manual_retry()
        end)
        -- mpv reports keys as typed in the active layout: R is `к` in a Russian layout.
        mp.add_forced_key_binding("к", "swarmplay-retry-lower-ru", function()
            manual_retry()
        end)
        mp.add_forced_key_binding("К", "swarmplay-retry-upper-ru", function()
            manual_retry()
        end)
        mp.add_forced_key_binding("MBTN_LEFT", "swarmplay-retry-mouse", function()
            local mx, my = mp.get_mouse_pos()
            local osd_w, osd_h = mp.get_osd_size()
            if not mx or not my or not osd_w or not osd_h or osd_w <= 0 or osd_h <= 0 then
                manual_retry()
                return
            end
            local vx = (mx / osd_w) * overlay.res_x
            local vy = (my / osd_h) * overlay.res_y
            if vx >= RETRY_BTN.x1 and vx <= (RETRY_BTN.x2 + 24)
                and vy >= (RETRY_BTN.y1 - 8) and vy <= (RETRY_BTN.y2 + 12) then
                manual_retry()
            end
        end)
    end
end

function manual_retry()
    -- The bindings only exist in the failed state; ignore a stray late key event.
    if shutting_down or state ~= "failed" then
        return
    end
    if engine_gone then
        -- The engine process is gone: reopening its URL cannot work. Starting the launcher
        -- again starts a new engine and hands the stream to this window (`swarmplay-switch`),
        -- which resets this state. Until then the failed screen stays, so R can be repeated.
        local link = link_from_engine_url(get_reopen_url())
        if link and launcher_available() then
            mp.msg.info("[reconnect] engine is gone; asking the launcher to start it again")
            start_launcher_detached({ link })
            show_status(tr("engine_restarting"), false)
            relaunch_timer = kill_timer(relaunch_timer)
            relaunch_timer = mp.add_timeout(RELAUNCH_WAIT_SECS, function()
                relaunch_timer = nil
                if state == "failed" and failed_message then
                    show_status(failed_message .. "\n" .. tr("retry_hint"), true)
                end
            end)
        end
        return
    end
    reset_stream_state(false)
    state = "reconnecting"
    reconnect_started = mp.get_time()
    show_status(peers_line(tr("reconnecting"), last_known_peers), false)
    schedule_polling(POLL_INTERVAL_SECS)
    trigger_reopen("manual retry", true)
end

local function enter_reconnecting(reason, reopen_immediately)
    if shutting_down or state == "failed" then
        return
    end
    local first_transition = (state ~= "reconnecting")
    if first_transition then
        state = "reconnecting"
        reconnect_started = mp.get_time()
        -- Keep counting from the start of a stall so the visible wait time never jumps back.
        waiting_since = stall_started or waiting_since or reconnect_started
        stop_stall_timer()
        schedule_polling(POLL_INTERVAL_SECS)
        mp.msg.info(string.format("[reconnect] %s (peers=%d)", reason, last_known_peers))
    end
    -- Only the first drop reopens immediately; repeated end-file/eof events while already
    -- reconnecting (e.g. the engine refusing the URL instantly) honor RETRY_INTERVAL_SECS.
    reopen_immediately = reopen_immediately and first_transition
    show_status(waiting_text(), false)
    if reconnect_timed_out() then
        give_up(reconnect_timeout_message("err_timeout"))
        return
    end
    trigger_reopen(reason, reopen_immediately)
end

local function waiting_label()
    if state == "reconnecting" then
        return string.format(tr(source_stalled and "waiting_source" or "waiting_data"), waiting_seconds())
    end
    return tr("connecting")
end

-- The engine answered, but the session this window plays is over: `/status` returned 404, or
-- `phase = "ended"`, which the engine reports for 60 s after a session ends before it answers 404.
-- `what` names the answer for the log ("status 404" or "status ended").
-- Updates `source_stalled` from a native status; logs only the transitions.
local function set_source_stalled(stalled, idle_ms)
    if stalled == source_stalled then
        return
    end
    source_stalled = stalled
    if stalled then
        mp.msg.info(string.format(
            "[stall] engine reports no new media for %.0fs; waiting instead of reopening",
            (tonumber(idle_ms) or 0) / 1000
        ))
    else
        mp.msg.info("[stall] engine is delivering media again")
        -- Give a connection that is still open a moment to resume on its own before a reopen.
        source_resumed_at = mp.get_time()
        last_reopen_at = source_resumed_at
    end
end

local function on_session_gone(what)
    set_source_stalled(false)
    if state == "playing" and saw_active_status then
        mp.msg.info("[reconnect] " .. what .. " mid-playback; reopening engine session")
        enter_reconnecting(what .. " mid-playback", true)
    elseif state == "reconnecting" then
        if reconnect_started and (mp.get_time() - reconnect_started) >= RECONNECT_TIMEOUT_SECS then
            give_up(tr("err_session_closed"))
        else
            show_status(waiting_text(), false)
            trigger_reopen(what, false)
        end
    else
        -- Before initial playback starts, /status can briefly return 404 (or always 404 for 302 Origin HLS).
        show_status(peers_line(tr("connecting"), 0), false)
    end
end

local function handle_engine_error(code, fallback_msg, reopen_reason, peers)
    local msg = code and map_error_code(code) or fallback_msg
    set_source_stalled(false)
    if FATAL_CODES[code] then
        give_up(msg)
        return
    end
    if state == "reconnecting" then
        if reconnect_started and (mp.get_time() - reconnect_started) >= RECONNECT_TIMEOUT_SECS then
            give_up(msg)
            return
        end
        if peers ~= nil then
            show_status(peers_line(string.format(tr("interrupted_retrying"), msg), peers), false)
        else
            show_status(string.format(tr("interrupted_retrying"), msg), false)
        end
        trigger_reopen(reopen_reason, false)
        return
    end
    if state == "playing" then
        enter_reconnecting(reopen_reason .. " mid-playback", true)
        return
    end
    give_up(msg)
end

local function handle_native_payload(data)
    if type(data) ~= "table" then
        return
    end

    local peers = tonumber(data.peers) or last_known_peers or 0
    last_known_peers = peers

    if data.phase == "failed" or (data.error ~= nil) then
        local code = (type(data.error) == "table") and data.error.code or nil
        handle_engine_error(code, map_error_code(code), "engine phase failed", peers)
        return
    end

    -- The session ended (`reason` is `source_ended`, `stopped` or `idle`). The engine is alive,
    -- so this is handled like a 404, not like `fail_engine_gone`.
    if data.phase == "ended" then
        local reason = type(data.reason) == "string" and data.reason:match("^[%w_]+$") or "unknown"
        mp.msg.info("[reconnect] session ended (reason=" .. reason .. ")")
        on_session_gone("status ended")
        return
    end

    set_source_stalled(data.stalled == true, data.idle_ms)

    if state == "playing" then
        return
    end

    local phase = data.phase
    if phase == "buffering" then
        local prebuffer_ms = math.max(tonumber(opts.prebuffer_ms) or 30000, 1)
        local buffer_ms = tonumber(data.buffer_ms) or 0
        local pct = math.min(100, math.max(0, math.floor((buffer_ms / prebuffer_ms) * 100)))
        show_status(peers_line(waiting_label(), peers, string.format(tr("buffer"), pct)), false)
    else
        show_status(peers_line(waiting_label(), peers), false)
    end

    if state == "reconnecting" and (phase == "connecting" or phase == "buffering" or phase == "playing") then
        if reconnect_timed_out() then
            give_up(reconnect_timeout_message("err_timeout"))
            return
        end
        trigger_reopen("status phase=" .. tostring(phase), false)
    end
end

local function handle_compat_payload(data)
    if type(data) ~= "table" then
        return
    end

    if data.error ~= nil then
        local code = (type(data.error) == "table") and data.error.code or nil
        handle_engine_error(code, map_error_code(code), "compat error", nil)
        return
    end

    local resp = data.response
    if type(resp) ~= "table" then
        if state ~= "playing" then
            show_status(peers_line(waiting_label(), 0), false)
        end
        return
    end

    if resp.error ~= nil then
        local code = (type(resp.error) == "table") and resp.error.code or nil
        handle_engine_error(code, map_error_code(code), "compat resp error", nil)
        return
    end

    local status = resp.status
    if status == "err" or status == "failed" then
        handle_engine_error(nil, tr("err_engine_stream"), "compat status failed", nil)
        return
    end

    local peers = tonumber(resp.peers) or 0
    last_known_peers = peers
    if state == "playing" then
        return
    end

    local speed_down = tonumber(resp.speed_down) or 0
    if speed_down > 0 then
        show_status(
            peers_line(waiting_label(), peers, string.format("%d KiB/s", math.floor(speed_down))),
            false
        )
    else
        show_status(peers_line(waiting_label(), peers), false)
    end

    if state == "reconnecting" then
        if reconnect_started and (mp.get_time() - reconnect_started) >= RECONNECT_TIMEOUT_SECS then
            give_up(tr("err_timeout"))
            return
        end
        trigger_reopen("compat status=" .. tostring(status), false)
    end
end

-- The engine process stopped (it answers neither the status request nor /healthz). Reopening
-- its URL cannot help; `manual_retry` starts the launcher again instead. A stream of a local
-- file has a private engine that only this window's launcher can restart, so it is final.
local function fail_engine_gone()
    local link, is_local = link_from_engine_url(get_reopen_url())
    mp.msg.warn(string.format("[reconnect] engine unreachable (%d probe rounds)", dead_rounds))
    if is_local then
        give_up(tr("err_engine_gone_local"), true)
        return
    end
    if not link or not launcher_available() then
        give_up(tr("err_engine_gone"), true)
        return
    end
    engine_gone = true
    give_up(tr("err_engine_gone"))
end

local function check_startup_or_reconnect_timeout()
    if state == "failed" or shutting_down then
        return
    end
    -- Before the early returns below: an engine that dies while `connecting` (after it had
    -- answered once) or while reconnecting must not wait for the timeouts.
    if state ~= "playing" and dead_rounds >= DEAD_ROUNDS_NEEDED then
        fail_engine_gone()
        return
    end
    if state == "reconnecting" and reconnect_started then
        if reconnect_timed_out() then
            give_up(reconnect_timeout_message("err_reconnect_timeout"))
        end
        return
    end
    if engine_healthy or state == "playing" then
        return
    end
    if (mp.get_time() - start_time) >= STARTUP_TIMEOUT_SECS then
        give_up(tr("err_engine_start"))
    end
end

-- Second half of a probe round: the status request got no answer (or there is none), so ask
-- /healthz. Any HTTP answer, however slow, proves the engine process lives and resets the
-- count; only rounds where both stay unanswered count towards `DEAD_ROUNDS_NEEDED`. The
-- caller has set `poll_in_flight`; it is cleared here.
local function probe_engine_health(poll_generation)
    local function finish()
        if poll_generation == generation then
            poll_in_flight = false
        end
        return not (shutting_down or state == "failed" or state == "playing"
            or state == "idle" or poll_generation ~= generation)
    end
    if not opts.health_url or opts.health_url == "" then
        if finish() then
            check_startup_or_reconnect_timeout()
        end
        return
    end
    http_get_async(opts.health_url, function(h_code, _)
        if not finish() then
            return
        end
        if h_code then
            dead_rounds = 0
            if state == "connecting" and not engine_healthy and h_code >= 200 and h_code < 500 then
                engine_healthy = true
            end
            if state == "connecting" then
                show_status(peers_line(tr("connecting"), 0), false)
            end
        else
            dead_rounds = dead_rounds + 1
        end
        if state == "reconnecting" then
            -- Keep the elapsed counter running while the engine does not answer.
            show_status(waiting_text(), false)
        end
        check_startup_or_reconnect_timeout()
    end)
end

function poll_status()
    if shutting_down or state == "failed" then
        return
    end
    if state == "reconnecting" then
        check_startup_or_reconnect_timeout()
        if state == "failed" then
            return
        end
    end
    if poll_in_flight then
        return
    end
    if state == "playing" and not saw_active_status then
        return
    end
    if not has_status_url() then
        -- Compat streams without a stat_url: no engine status to poll, but keep the overlay
        -- clock ticking and keep retrying within the reconnect window.
        if state == "reconnecting" then
            show_status(waiting_text(), false)
            check_startup_or_reconnect_timeout()
            if state == "failed" then
                return
            end
            trigger_reopen("no status url", false)
            -- No status to answer either: /healthz alone tells whether the engine is gone.
            poll_in_flight = true
            probe_engine_health(generation)
        end
        return
    end

    poll_in_flight = true
    local poll_generation = generation
    http_get_async(opts.status_url, function(http_code, body)
        if shutting_down or state == "failed" or poll_generation ~= generation then
            -- A late answer for a previous stream must not clear the new stream's in-flight flag.
            if poll_generation == generation then
                poll_in_flight = false
            end
            return
        end

        if not http_code then
            if state ~= "playing" then
                -- Keep poll_in_flight = true until the nested health probe finishes.
                probe_engine_health(poll_generation)
                return
            end
            poll_in_flight = false
            check_startup_or_reconnect_timeout()
            return
        end

        poll_in_flight = false
        engine_healthy = true
        dead_rounds = 0

        if http_code == 404 then
            on_session_gone("status 404")
            return
        end

        if http_code >= 200 and http_code < 300 and body ~= "" then
            -- Playback may have started before this first answer arrived (a slow first request,
            -- typical on Windows); `mark_playing` then stopped polling. Start the watchdog now,
            -- or a session the engine closes mid-playback would go unnoticed.
            if not saw_active_status and state == "playing" and not poll_timer then
                schedule_polling(WATCHDOG_INTERVAL_SECS)
            end
            saw_active_status = true
            local data = utils.parse_json(body)
            if opts.api_mode == "compat" then
                handle_compat_payload(data)
            else
                handle_native_payload(data)
            end
        elseif http_code == 422 or http_code == 503 or http_code == 507 then
            local data = (body ~= "") and utils.parse_json(body) or nil
            local code = (type(data) == "table" and type(data.error) == "table") and data.error.code or nil
            if http_code == 503 and not code then code = "capacity" end
            if http_code == 507 and not code then code = "no_space" end
            handle_engine_error(code, map_error_code(code), "http " .. tostring(http_code), nil)
        end
    end)
end

local function mark_playing()
    -- Also ignores late time-pos / playback-restart events of a stream that Esc just stopped.
    if shutting_down or state == "idle" then
        return
    end
    dead_rounds = 0
    local was_reconnecting = (state == "reconnecting")
    if state == "connecting" then
        -- Used by the ADR 0002 prebuffer benchmark (grep `[startup]` in mpv.log).
        mp.msg.info(string.format(
            "[startup] first playback after %.1fs (prebuffer_ms=%d)",
            mp.get_time() - start_time,
            tonumber(opts.prebuffer_ms) or 0
        ))
    end
    state = "playing"
    reconnect_started = nil
    waiting_since = nil
    stop_stall_timer()
    last_paused_for_cache = false
    remove_retry_bindings()
    clear_overlay()
    if was_reconnecting then
        mp.msg.info("[reconnect] stream resumed cleanly")
    end
    if saw_active_status then
        schedule_polling(WATCHDOG_INTERVAL_SECS)
    else
        stop_polling()
    end
end

local function on_file_loaded()
    if not initial_stream_url then
        initial_stream_url = mp.get_property("path")
    end
end

local function on_playback_restart()
    local eof = mp.get_property_bool("eof-reached", false)
    if not eof then
        mark_playing()
    end
end

-- Observed for the whole session, never re-registered: a new `observe_property` reports the
-- current value at once, and during a stall that is the old, still valid `time-pos`, which
-- would end a reconnect the moment it starts. Only a change of `time-pos` means playback.
local function on_time_pos(_, value)
    if value ~= nil and value >= 0 and not mp.get_property_bool("eof-reached", false) then
        if state ~= "playing" then
            mark_playing()
        end
    end
end

-- Number of upcoming end-file events caused by intercepted (redirected) loads to ignore.
local ignore_end_files = 0

local function on_eof_reached(_, reached)
    if reached and not shutting_down and state ~= "failed" and state ~= "idle" then
        enter_reconnecting("eof-reached", true)
    end
end

local function on_end_file(event)
    if ignore_end_files > 0 and event and event.reason == "error" then
        ignore_end_files = ignore_end_files - 1
        return
    end
    if shutting_down or state == "failed" or state == "idle" then
        return
    end
    if event and (event.reason == "eof" or event.reason == "error") then
        enter_reconnecting("end-file:" .. tostring(event.reason), true)
    end
end

function stop_stall_timer()
    stall_timer = kill_timer(stall_timer)
    stall_started = nil
end

local function check_stall()
    if shutting_down or state ~= "playing" or not stall_started then
        stop_stall_timer()
        return
    end
    local stalled_for = mp.get_time() - stall_started
    if source_stalled then
        -- The engine itself has no new media: keep the open connection and wait for it
        -- (data resumes on the same connection); a reopen would only drop mpv's state.
        if stalled_for >= SOURCE_STALL_TIMEOUT_SECS then
            give_up(tr("err_source_stalled"))
            return
        end
    elseif (mp.get_time() - math.max(stall_started, source_resumed_at or 0)) >= STALL_REOPEN_SECS then
        -- Counted from the later of the stall start and the engine's recovery: after a recovery
        -- mpv needs a few seconds to refill its cache on the same connection.
        -- Carry the stall start over so the overlay keeps counting instead of resetting.
        local stalled_since = stall_started
        stop_stall_timer()
        waiting_since = stalled_since
        enter_reconnecting(string.format("stalled %.0fs in paused-for-cache", stalled_for), true)
        return
    end
    if stalled_for >= STALL_OVERLAY_SECS then
        -- Bypass show_status(): it intentionally clears non-error text while `playing`.
        waiting_since = stall_started
        overlay.data = string.format(
            "{\\an7\\pos(32,28)\\fs24\\bord2\\shad1\\c&HFFFFFF&\\3c&H101010&}%s",
            to_ass(waiting_text())
        )
        overlay:update()
    end
end

local function on_paused_for_cache(_, buffering)
    local now_buffering = buffering == true
    if now_buffering and not last_paused_for_cache and state == "playing" and not shutting_down then
        rebuffer_count = rebuffer_count + 1
        stall_started = mp.get_time()
        if not stall_timer then
            stall_timer = mp.add_periodic_timer(1.0, check_stall)
        end
    elseif not now_buffering and last_paused_for_cache then
        stop_stall_timer()
        if state == "playing" then
            waiting_since = nil
            clear_overlay()
        end
    end
    last_paused_for_cache = now_buffering
end

local function log_debug_stats()
    if shutting_down then
        return
    end
    local dropped_vo = mp.get_property_number("frame-drop-count", 0)
    local dropped_dec = mp.get_property_number("decoder-frame-drop-count", 0)
    local hwdec = mp.get_property("hwdec-current", "none")
    local avsync = mp.get_property_number("avsync")
    local cache_dur = mp.get_property_number("demuxer-cache-duration", 0)
    local paused_cache = mp.get_property_bool("paused-for-cache", false) and "yes" or "no"
    local avsync_str = avsync and string.format("%.3f", avsync) or "n/a"
    mp.msg.info(string.format(
        "[stats] dropped_vo=%d dropped_dec=%d hwdec=%s avsync=%s cache_dur=%.2fs paused_for_cache=%s rebuffers=%d",
        math.floor(dropped_vo),
        math.floor(dropped_dec),
        tostring(hwdec),
        avsync_str,
        cache_dur,
        paused_cache,
        rebuffer_count
    ))
end

local function cleanup()
    shutting_down = true
    generation = generation + 1
    poll_in_flight = false
    stop_polling()
    stop_stall_timer()
    stats_timer = kill_timer(stats_timer)
    live_timer = kill_timer(live_timer)
    notice_timer = kill_timer(notice_timer)
    cancel_stream_requests()
    cancel_bridge_requests()
    remove_retry_bindings()
    remove_paste_bindings()
    clear_overlay()
end

-- Expose the engine URL being served so a later launcher can close the previous engine session
-- even while mpv idles between reconnect attempts (`path` is unset then). Requires mpv >= 0.36.
local published_stream_url = ""
local function publish_current_stream(url)
    published_stream_url = url or ""
    pcall(mp.set_property_native, "user-data/swarmplay/stream_url", published_stream_url)
end

-- ---------------------------------------------------------------------------------------
-- Links pasted (Ctrl+V) or dropped into the window, and the "Swarmplay" menu.
-- Every action runs the launcher (SWARMPLAY_LAUNCHER) with a fixed argument vector through
-- mpv's `subprocess` command (no shell). A link is validated with `--check-link` and then
-- opened with `swarmplay <link>`, exactly like a click in the browser (same validation, same
-- single-window handoff).
-- ---------------------------------------------------------------------------------------
local MAX_LINK_LEN = 4096
local link_state = nil


-- ASS drawing of a filled rounded rectangle `w` x `h` with corner radius `r`, its top-left
-- corner at (x, y). Each corner is one cubic Bezier through the rectangle's corner point.
local function rounded_box_ass(x, y, w, h, r, fill)
    return string.format(
        "{\\an7\\pos(%d,%d)\\bord0\\shad0\\1c&H%s&\\p1}"
            .. "m %d 0 l %d 0 b %d 0 %d 0 %d %d l %d %d b %d %d %d %d %d %d "
            .. "l %d %d b 0 %d 0 %d 0 %d l 0 %d b 0 0 0 0 %d 0{\\p0}",
        x, y, fill,
        r, w - r, w, w, w, r,
        w, h - r, w, h, w, h, w - r, h,
        r, h, h, h, h - r,
        r, r
    )
end

-- The idle screen's "Paste" button: a filled box in the app's accent color with a white label.
local function paste_button_ass()
    local w = PASTE_BTN.x2 - PASTE_BTN.x1
    local h = PASTE_BTN.y2 - PASTE_BTN.y1
    return rounded_box_ass(PASTE_BTN.x1, PASTE_BTN.y1, w, h, 12, "B0409A")
        .. string.format(
            "\n{\\an5\\pos(%d,%d)\\fs28\\b1\\bord0\\shad0\\c&HFFFFFF&}%s",
            math.floor((PASTE_BTN.x1 + PASTE_BTN.x2) / 2),
            math.floor((PASTE_BTN.y1 + PASTE_BTN.y2) / 2),
            ass_escape(tr("paste_button"))
        )
end

-- Centered text while waiting for a link: the idle title and hint, or a notice (`text`) that
-- temporarily replaces both. The "Paste" button stays in the idle state either way.
local function show_center(text, is_error, hint)
    if shutting_down then
        return
    end
    local color = is_error and "\\c&H6B6BFF&" or "\\c&HFFFFFF&"
    local button_ass = ""
    if state == "idle" then
        button_ass = "\n" .. paste_button_ass()
        if not paste_bindings_active then
            paste_bindings_active = true
            -- Shadows `MBTN_LEFT cycle pause` from input.conf only while the idle screen is
            -- shown; clicks outside the button keep that behavior.
            mp.add_forced_key_binding("MBTN_LEFT", "swarmplay-paste-mouse", function()
                if state ~= "idle" then
                    remove_paste_bindings()
                    mp.commandv("cycle", "pause")
                    return
                end
                local mx, my = mp.get_mouse_pos()
                local osd_w, osd_h = mp.get_osd_size()
                if mx and my and osd_w and osd_h and osd_w > 0 and osd_h > 0 then
                    local vx = (mx / osd_w) * overlay.res_x
                    local vy = (my / osd_h) * overlay.res_y
                    if vx >= PASTE_BTN.x1 and vx <= PASTE_BTN.x2 and vy >= PASTE_BTN.y1 and vy <= PASTE_BTN.y2 then
                        mp.commandv("script-message-to", mp.get_script_name(), "swarmplay-menu", "paste-link")
                        return
                    end
                end
                mp.commandv("cycle", "pause")
            end)
        end
    end
    local hint_ass = ""
    if hint then
        hint_ass = string.format(
            "\n{\\an5\\pos(640,%d)\\fs22\\bord1.5\\shad0\\c&HC8C8C8&\\3c&H101010&}%s",
            IDLE_HINT_Y,
            to_ass(hint)
        )
    end
    local text_y = hint and IDLE_TITLE_Y or math.floor((IDLE_TITLE_Y + IDLE_HINT_Y) / 2)
    overlay.data = string.format(
        "{\\an5\\pos(640,%d)\\fs34\\bord2.5\\shad1%s\\3c&H101010&}%s%s%s",
        text_y,
        color,
        to_ass(text),
        hint_ass,
        button_ass
    )
    overlay:update()
end

local function show_idle_hint()
    if state == "idle" then
        show_center(tr("idle_title"), false, tr("idle_hint"))
    end
end

-- Shows a short message (centered while waiting for a link, top-left otherwise), then restores
-- the idle hint or clears it. Status polls redraw their own text while connecting.
local function show_notice(text, is_error, secs)
    if shutting_down then
        return
    end
    notice_timer = kill_timer(notice_timer)
    if state == "idle" then
        show_center(text, is_error)
    else
        local color = is_error and "\\c&H6B6BFF&" or "\\c&HFFFFFF&"
        overlay.data = string.format("{\\an7\\pos(32,28)\\fs24\\bord2\\shad1%s\\3c&H101010&}%s", color, to_ass(text))
        overlay:update()
    end
    notice_timer = mp.add_timeout(secs or 6, function()
        notice_timer = nil
        if shutting_down then
            return
        end
        if state == "idle" then
            show_idle_hint()
        elseif state == "playing" then
            clear_overlay()
        end
    end)
end

local function launcher_command(args)
    local cmd = { LAUNCHER }
    for _, arg in ipairs(args) do
        cmd[#cmd + 1] = arg
    end
    return cmd
end

-- Launcher bridge (BRIDGE): requests by id, answered by the launcher with
-- `script-message-to swarmplay_status swarmplay-launcher-reply <id> <1|0> <stdout>`.
local bridge_pending = {}
local bridge_next_id = 0
local BRIDGE_TIMEOUT_SECS = 20

function launcher_available()
    return BRIDGE or LAUNCHER ~= ""
end

mp.register_script_message("swarmplay-launcher-reply", function(id, ok, out)
    local pending = bridge_pending[id]
    if not pending then
        return
    end
    bridge_pending[id] = nil
    kill_timer(pending.timer)
    pending.callback(ok == "1", (out or ""):gsub("\r", ""):gsub("%s+$", ""))
end)

cancel_bridge_requests = function()
    for _, pending in pairs(bridge_pending) do
        kill_timer(pending.timer)
    end
    bridge_pending = {}
end

-- Requests wait until the launcher has connected (it sets this property), so none is lost.
local bridge_ready = false
local bridge_queue = {}

local function send_bridge_command(cmd)
    -- `unpack` is global in Lua 5.1 / LuaJIT, `table.unpack` in later versions.
    local unpack_args = table.unpack or unpack
    mp.commandv(unpack_args(cmd))
end

if BRIDGE then
    mp.observe_property("user-data/swarmplay/bridge_ready", "bool", function(_, ready)
        if ready and not bridge_ready then
            bridge_ready = true
            local queued = bridge_queue
            bridge_queue = {}
            for _, cmd in ipairs(queued) do
                send_bridge_command(cmd)
            end
        end
    end)
end

local function bridge_request(mode, args, callback)
    bridge_next_id = bridge_next_id + 1
    local id = tostring(bridge_next_id)
    if callback then
        bridge_pending[id] = {
            callback = callback,
            -- The launcher should always answer; never leave the action hanging.
            timer = mp.add_timeout(BRIDGE_TIMEOUT_SECS, function()
                local pending = bridge_pending[id]
                bridge_pending[id] = nil
                if pending then
                    pending.callback(false, "")
                end
            end),
        }
    end
    local cmd = { "script-message", "swarmplay-launcher-request", id, mode }
    for _, arg in ipairs(args) do
        cmd[#cmd + 1] = arg
    end
    if bridge_ready then
        send_bridge_command(cmd)
    else
        bridge_queue[#bridge_queue + 1] = cmd
    end
end

local function run_launcher(args, callback)
    if BRIDGE then
        bridge_request("run", args, callback)
        return
    end
    if LAUNCHER == "" then
        callback(false, "")
        return
    end
    mp.command_native_async({
        name = "subprocess",
        args = launcher_command(args),
        playback_only = false,
        capture_stdout = true,
        capture_stderr = true,
    }, function(success, result, _)
        if shutting_down then
            return
        end
        local out = ((result and result.stdout) or ""):gsub("\r", ""):gsub("%s+$", "")
        callback(success and result ~= nil and result.status == 0, out)
    end)
end

function start_launcher_detached(args)
    if BRIDGE then
        bridge_request("detach", args, nil)
        return
    end
    if LAUNCHER == "" then
        return
    end
    mp.command_native({
        name = "subprocess",
        args = launcher_command(args),
        playback_only = false,
        detach = true,
    })
end

local function first_line(text)
    local trimmed = tostring(text or ""):match("^%s*(.-)%s*$") or ""
    return trimmed:match("^[^\r\n]*") or ""
end

-- `resume_url`: stream to reopen when a drop replaced it and the dropped text is invalid.
local function submit_link(raw, resume_url)
    local link = first_line(raw)
    if link == "" then
        show_notice(tr("paste_empty"), true)
        return
    end
    if #link > MAX_LINK_LEN then
        -- Let the launcher report "too long" without passing an unbounded argument.
        link = link:sub(1, MAX_LINK_LEN + 1)
    end
    if not launcher_available() then
        show_notice(tr("no_launcher"), true)
        return
    end
    show_notice(tr("opening"), false, 15)
    local submit_generation = generation
    run_launcher({ "--check-link", link }, function(ok, out)
        if shutting_down then
            return
        end
        if ok then
            mp.msg.info("[link] valid link received; opening it through the launcher")
            start_launcher_detached({ link })
            return
        end
        local reason = out:match("^invalid%s+(.*)$") or out
        if reason == "" then
            reason = "?"
        end
        -- The reason never contains the text itself (only what is wrong with it).
        mp.msg.info("[link] rejected pasted or dropped text: " .. reason)
        if submit_generation ~= generation then
            -- Another stream was opened meanwhile: do not show a stale notice or replace it.
            return
        end
        show_notice(string.format(tr("link_invalid"), reason), true, 8)
        if resume_url and resume_url ~= "" then
            mp.commandv("loadfile", resume_url, "replace")
        end
    end)
end

-- Clipboard tools for mpv builds without `clipboard/text` (before 0.40, or 0.40 on X11):
-- tried in this order, the first one that runs and prints text wins.
local CLIPBOARD_COMMANDS = {
    { "wl-paste", "--no-newline", "--type", "text" },
    { "xclip", "-o", "-selection", "clipboard" },
    { "xsel", "--output", "--clipboard" },
}
-- A link is at most 4 KiB (`MAX_INPUT_LEN` in the launcher); more is not a link anyway.
local CLIPBOARD_MAX_BYTES = 8192

local function read_clipboard_with_tools(callback, index)
    index = index or 1
    local cmd = CLIPBOARD_COMMANDS[index]
    if not cmd then
        callback(nil)
        return
    end
    mp.command_native_async({
        name = "subprocess",
        args = cmd,
        playback_only = false,
        capture_stdout = true,
        capture_stderr = true,
        capture_size = CLIPBOARD_MAX_BYTES,
    }, function(success, result, _)
        if shutting_down then
            return
        end
        local text = success and result and result.status == 0 and result.stdout or nil
        if text and text ~= "" then
            callback(text)
        else
            read_clipboard_with_tools(callback, index + 1)
        end
    end)
end

local function paste_link()
    local ok, text = pcall(mp.get_property, "clipboard/text")
    if ok and text ~= nil then
        if text == "" then
            show_notice(tr("paste_empty"), true)
        else
            submit_link(text, nil)
        end
        return
    end
    -- No clipboard property in this mpv build (Windows builds always have it).
    if package.config:sub(1, 1) == "\\" then
        show_notice(tr("paste_empty"), true)
        return
    end
    read_clipboard_with_tools(function(tool_text)
        if tool_text == nil then
            show_notice(tr("paste_empty"), true)
        else
            submit_link(tool_text, nil)
        end
    end)
end

-- `http://127.0.0.1:<port>/...` only: the port must be followed directly by the path, so
-- `http://127.0.0.1:x@other.host/` (user info before another host) does not match.
local function is_engine_url(url)
    return type(url) == "string" and url:match("^http://127%.0%.0%.1:%d+/") ~= nil
end

-- Dropped links / files (and any other non-engine load) never reach mpv directly: they are
-- replaced by an empty `null://` stream and validated by the launcher instead.
local function on_load_hook()
    local url = mp.get_property("stream-open-filename", "")
    if url == "" or url == "null://" or is_engine_url(url) then
        return
    end
    mp.msg.info("[link] intercepted a dropped or opened item; validating it with the launcher")
    local resume = (state ~= "idle") and get_reopen_url() or nil
    ignore_end_files = ignore_end_files + 1
    mp.set_property("stream-open-filename", "null://")
    submit_link(url, resume)
end

local function link_state_label(value)
    local labels = {
        on = "state_on",
        off = "state_off",
        ["other-copy"] = "state_other_copy",
        ["other-app"] = "state_other_app",
        checking = "state_checking",
    }
    return tr(labels[value] or "state_unsupported")
end

local function build_menu(current)
    local function item(title_key, action, hint)
        return {
            title = tr(title_key),
            hint = hint,
            value = { "script-message-to", "swarmplay_status", "swarmplay-menu", action },
        }
    end
    local items = {}
    items[#items + 1] = item("menu_paste", "paste-link", tr("paste_hint"))
    if not SANDBOXED then
        items[#items + 1] = item("link_handling", "toggle-links", link_state_label(current))
    end
    items[#items + 1] = item("check_updates", "check-updates")
    items[#items + 1] = item("open_logs", "open-logs")
    items[#items + 1] = item("about", "about")
    return {
        type = "swarmplay",
        title = tr("menu_title"),
        items = items,
    }
end

local function open_swarmplay_menu()
    mp.commandv("script-message-to", "uosc", "open-menu", utils.format_json(build_menu(link_state or "checking")))
    if SANDBOXED then
        return
    end
    run_launcher({ "--link-status" }, function(ok, out)
        link_state = ok and out or "unsupported"
        mp.commandv("script-message-to", "uosc", "update-menu", utils.format_json(build_menu(link_state)))
    end)
end

local function on_menu_action(action)
    if action == "paste-link" then
        paste_link()
    elseif action == "toggle-links" then
        if SANDBOXED or link_state == "unsupported" then
            show_notice(tr("links_failed"), true)
            return
        end
        local turn_on = link_state ~= "on"
        run_launcher({ turn_on and "--register" or "--unregister" }, function(ok)
            if ok then
                link_state = turn_on and "on" or "off"
                show_notice(tr(turn_on and "links_on" or "links_off"), false)
            else
                show_notice(tr("links_failed"), true)
            end
        end)
    elseif action == "check-updates" then
        show_notice(tr("updates_checking"), false, 15)
        run_launcher({ "--check-updates" }, function(_, out)
            local version = out:match("^update%s+(%S+)")
            if version then
                show_notice(string.format(tr("updates_available"), version), false, 8)
                start_launcher_detached({ "--open-releases" })
            elseif out == "latest" then
                show_notice(tr("updates_latest"), false)
            else
                show_notice(string.format(tr("updates_failed"), out:match("^error%s+(.*)$") or "?"), true)
            end
        end)
    elseif action == "open-logs" then
        start_launcher_detached({ "--open-logs" })
    elseif action == "about" then
        show_notice(string.format(tr("about_text"), APP_VERSION), false, 10)
    end
end

-- mpv reports keys as typed in the active layout, so Ctrl+V is also bound for Caps Lock
-- (`Ctrl+V`) and for a Russian layout (`Ctrl+м`, `Ctrl+М`), where the same physical key
-- arrives with another letter.
for i, key in ipairs({ "ctrl+v", "ctrl+V", "ctrl+м", "ctrl+М" }) do
    mp.add_forced_key_binding(key, "swarmplay-paste-" .. i, paste_link)
end
mp.add_hook("on_load", 10, on_load_hook)
mp.register_script_message("swarmplay-open-menu", open_swarmplay_menu)
mp.register_script_message("swarmplay-menu", on_menu_action)
-- Test hook (tests/idle_window.rs): submit text as if it had been pasted.
mp.register_script_message("swarmplay-submit-link", function(text)
    submit_link(text, nil)
end)

-- Single-window mode: a second `swarmplay <link>` launcher sends
--   script-message-to swarmplay_status swarmplay-switch <stream> <status> <reopen> <health> <api_mode>
-- over mpv's JSON IPC. Reset all per-stream state, then replace the playing file.
local function on_switch(stream_url, status_url, reopen_url, health_url, api_mode)
    if shutting_down or not stream_url or stream_url == "" then
        return
    end
    mp.msg.info("[switch] replacing stream in the existing window")
    opts.status_url = status_url or ""
    opts.reopen_url = reopen_url or ""
    if health_url and health_url ~= "" then
        opts.health_url = health_url
    end
    opts.api_mode = (api_mode == "compat") and "compat" or "native"

    reset_stream_state(true)
    remove_paste_bindings()
    state = "connecting"
    start_time = mp.get_time()
    engine_healthy = not has_status_url()
    last_known_peers = 0
    initial_stream_url = stream_url
    publish_current_stream(stream_url)

    show_status(peers_line(tr("connecting"), 0), false)
    schedule_polling(POLL_INTERVAL_SECS)
    mp.commandv("loadfile", stream_url, "replace")
    mp.set_property_bool("pause", false)
end

mp.register_script_message("swarmplay-switch", on_switch)

-- Esc (input.conf: `ESC script-message-to swarmplay_status swarmplay-escape`) steps back
-- instead of quitting:
--   fullscreen      -> leave fullscreen, nothing else;
--   a stream shown  -> stop it and return this same window to the waiting screen;
--   waiting screen  -> nothing.
-- The binding lives in input.conf (not forced), so uosc's own forced Esc binding, which exists
-- only while one of its menus is open, takes precedence and closes the menu first.
local CLOSE_SESSION_REQUEST = "swarmplay-close-session-request"

-- Esc in the first moments of a window can come before the launcher's relay is connected.
-- The close request then waits for it like an early status request (released by the relay
-- property, at the latest by the relay wait deadline) instead of being dropped.
local pending_close_url = nil
local pending_close_timer = nil

local function flush_pending_close()
    pending_close_timer = kill_timer(pending_close_timer)
    local stream = pending_close_url
    pending_close_url = nil
    if not stream then
        return
    end
    if stream == published_stream_url then
        -- The same stream plays again; its session must stay open.
        return
    end
    if relay_ready() then
        mp.commandv("script-message", CLOSE_SESSION_REQUEST, stream)
    else
        mp.msg.info("[idle] launcher relay unavailable; the engine closes the idle session itself")
    end
end

if RELAY_EXPECTED then
    mp.observe_property(RELAY_PROPERTY, "bool", function(_, ready)
        if ready == true and pending_close_url then
            flush_pending_close()
        end
    end)
end

local function request_session_close(stream)
    if relay_ready() then
        mp.commandv("script-message", CLOSE_SESSION_REQUEST, stream)
        return
    end
    local remaining = relay_wait_until - mp.get_time()
    if RELAY_EXPECTED and relay_failures == 0 and remaining > 0 then
        pending_close_url = stream
        pending_close_timer = kill_timer(pending_close_timer)
        pending_close_timer = mp.add_timeout(math.max(0.01, remaining), flush_pending_close)
        return
    end
    mp.msg.info("[idle] launcher relay unavailable; the engine closes the idle session itself")
end

local function return_to_idle()
    -- Same lifecycle reset as on_switch: late replies of this stream are ignored.
    stop_polling()
    reset_stream_state(true)

    -- Ask the launcher to close the engine session of this stream (native sessions only; the
    -- launcher validates the URL again). Without the relay (curl fallback) the engine's own
    -- idle handling closes the session.
    local stream = published_stream_url
    if stream:match("^http://127%.0%.0%.1:%d+/streams/ace/") then
        request_session_close(stream)
    end

    -- Set before `stop`: the resulting end-file must not be treated as a dropped stream.
    state = "idle"
    opts.status_url = ""
    opts.reopen_url = ""
    initial_stream_url = nil
    publish_current_stream("")
    engine_healthy = true
    last_known_peers = 0
    ignore_end_files = 0

    mp.msg.info("[idle] stream stopped; window is waiting for a link")
    -- `stop` keeps the window open: mpv runs with idle=yes and force-window.
    mp.commandv("stop")
    mp.set_property_bool("pause", false)
    clear_overlay()
    show_idle_hint()
end

local function on_escape()
    if shutting_down then
        return
    end
    if mp.get_property_bool("fullscreen", false) then
        mp.set_property_bool("fullscreen", false)
        return
    end
    if state == "idle" then
        return
    end
    return_to_idle()
end

-- ---------------------------------------------------------------------------------------------
-- "Go to live" button (uosc managed button "live", declared in uosc.conf `controls=`).
-- "Live edge" = the end of mpv's demuxer cache, i.e. what the engine has delivered so far. After
-- an engine stall recovers it bursts the backlog, so the cache can sit 12-32 s ahead of the
-- playback position: the viewer is that far behind, and this button is the way back.
-- ---------------------------------------------------------------------------------------------
-- Live P2P delivery has jitter, so "at live" is a tolerance, not an exact match: playback counts
-- as live while the cache is at most LIVE_AHEAD_MAX_SECS ahead. Re-entering "live" needs
-- LIVE_AHEAD_HYSTERESIS_SECS less, so the button does not flicker around the threshold.
local LIVE_AHEAD_MAX_SECS = 10.0
local LIVE_AHEAD_HYSTERESIS_SECS = 2.0
-- A jump lands this far before the cache end. Landing on the very end would underrun at once
-- (mpv.conf `cache-pause-wait=3` then rebuffers for 3 s); 4.5 s keeps more than that in hand.
local LIVE_JUMP_MARGIN_SECS = 4.5
-- A jump shorter than this is not worth a seek (and a seek that short could land behind us).
local LIVE_MIN_JUMP_SECS = 1.0
-- Button refresh period. The state comes from properties that change many times a second, so it
-- is sampled once per period (and sent to uosc only when it changed) instead of observed.
local LIVE_REFRESH_SECS = 1.0
-- uosc may finish loading after this script (scripts load in directory order), and a
-- `script-message-to` sent before its handler exists is lost: the first refreshes re-send the
-- button every time so it never stays as uosc's "Uninitialized button" placeholder.
local LIVE_RESEND_TICKS = 10
-- uosc draws a managed button's `icon` as ASS text and copies the string into the event as is, so
-- override tags inside it style the label while the layout, click, tooltip, hover, fade with the
-- controls and DPI scaling all stay uosc's (`set-button` itself cannot set colors): a red dot and
-- white bold "LIVE" at the edge, all grey when behind. uosc adds the dark outline (`text_border`).
-- `\fscx`/`\fscy` shrink uosc's icon-sized font and follow its scale. Colors are ASS BGR. This
-- relies on the pinned uosc not escaping `icon`; a uosc that does would show the tags as text.
local LIVE_TEXT_SCALE = 70
local LIVE_DOT_SCALE = 100
local LIVE_COLOR_DOT = "&H3C3CE6&"
local LIVE_COLOR_TEXT = "&HFFFFFF&"
local LIVE_COLOR_BEHIND = "&H9A9A9A&"
local live_at_edge = false
local live_sent = nil
local live_ticks = 0

-- Where playback is relative to the demuxer cache: `ahead` = seconds of media between the playback
-- position and the cache end, `seek_end` = the last position inside the seekable cache range
-- that holds the playback position, or nil while no such range exists yet. Returns nil when
-- nothing is loaded or the demuxer reports no cache. The seekable range can end well before the
-- cache end (it ends at the last keyframe mpv can seek to), and the live HTTP stream itself is
-- not seekable (`seekable=no`): a seek inside the range is served from the cache, a seek past
-- it fails ("Cannot seek in this stream"). So jumps are clamped to `seek_end`, and there is no
-- jump at all while `seek_end` is nil. The button stays visible meanwhile; it does not blink
-- out right after a jump just because the new position is past the last seekable keyframe.
local function live_cache_info()
    local pos = mp.get_property_number("time-pos")
    local cache = mp.get_property_native("demuxer-cache-state")
    if pos == nil or type(cache) ~= "table" then
        return nil
    end
    local cache_end = tonumber(cache["cache-end"])
    if cache_end == nil then
        return nil
    end
    local seek_end = nil
    local ranges = cache["seekable-ranges"]
    if type(ranges) == "table" then
        for _, range in ipairs(ranges) do
            local first, last = tonumber(range.start), tonumber(range["end"])
            if first and last and first <= pos and pos <= last then
                seek_end = last
                break
            end
        end
    end
    return { pos = pos, ahead = math.max(cache_end - pos, 0), seek_end = seek_end }
end

-- The button only exists while a stream plays (not while waiting, connecting, reconnecting or
-- failed). Whether a jump is possible right now is decided by `go_to_live`.
local function live_button_available()
    return not shutting_down and state == "playing" and mp.get_property("path") ~= nil
end

-- The text font is the one uosc uses for its own text (mpv's `osd-font`); characters that could
-- end an ASS tag or block are dropped so the option cannot break the label.
-- The dot is U+25CF written as UTF-8 decimal escapes (valid in every Lua version mpv embeds).
local function live_label(at_edge)
    local font = (mp.get_property("osd-font") or ""):gsub("[{}\\]", "")
    if font == "" then
        font = "sans-serif"
    end
    local dot = at_edge and LIVE_COLOR_DOT or LIVE_COLOR_BEHIND
    local text = at_edge and LIVE_COLOR_TEXT or LIVE_COLOR_BEHIND
    return string.format(
        "{\\fn%s\\b1\\fscx%d\\fscy%d\\1c%s}\226\151\143{\\fscx%d\\fscy%d\\1c%s} LIVE",
        font, LIVE_DOT_SCALE, LIVE_DOT_SCALE, dot, LIVE_TEXT_SCALE, LIVE_TEXT_SCALE, text
    )
end

local function send_live_button(json)
    -- Every argument is its own list element; nothing is concatenated into a command string.
    mp.commandv("script-message-to", "uosc", "set-button", "live", json)
end

local function refresh_live_button()
    local info = live_button_available() and live_cache_info() or nil
    local data
    if info == nil then
        live_at_edge = false
        data = { icon = "sensors", hide = true }
    else
        local limit = LIVE_AHEAD_MAX_SECS
        if not live_at_edge then
            limit = limit - LIVE_AHEAD_HYSTERESIS_SECS
        end
        live_at_edge = not mp.get_property_bool("pause", false) and info.ahead <= limit
        data = {
            icon = live_label(live_at_edge),
            -- Never `active`: uosc would fill the button white and invert the label colors.
            tooltip = live_at_edge and "Live" or "Go to live",
            command = { "script-message-to", "swarmplay_status", "swarmplay-go-live" },
        }
    end
    local json = utils.format_json(data)
    live_ticks = live_ticks + 1
    if json and (json ~= live_sent or live_ticks <= LIVE_RESEND_TICKS) then
        live_sent = json
        send_live_button(json)
    end
end

local function go_to_live()
    if not live_button_available() then
        return
    end
    local info = live_cache_info()
    if info == nil then
        return
    end
    local target = info.pos
    if info.seek_end ~= nil then
        target = math.min(info.pos + info.ahead - LIVE_JUMP_MARGIN_SECS, info.seek_end)
    end
    -- Nothing worth skipping (already within the margin, or no seekable range yet): only make
    -- sure playback is running.
    if target - info.pos >= LIVE_MIN_JUMP_SECS then
        mp.msg.info(string.format(
            "[live] jumping %.1fs forward (cache ahead %.1fs)", target - info.pos, info.ahead
        ))
        -- The live HTTP stream reports `seekable=no`, but mpv serves a seek from the demuxer
        -- cache when the target lies inside a `seekable-ranges` entry; `target` is clamped to
        -- the range holding the playback position, so `force-seekable` is not needed (and it
        -- would turn a miss into a low-level seek on a stream the engine cannot rewind).
        mp.commandv("seek", string.format("%.3f", target), "absolute+exact")
    end
    if mp.get_property_bool("pause", false) then
        mp.set_property_bool("pause", false)
    end
    refresh_live_button()
end

mp.register_script_message("swarmplay-go-live", go_to_live)
mp.observe_property("pause", "bool", refresh_live_button)
live_timer = mp.add_periodic_timer(LIVE_REFRESH_SECS, refresh_live_button)
refresh_live_button()

mp.register_script_message("swarmplay-escape", on_escape)
mp.register_event("file-loaded", on_file_loaded)
mp.register_event("playback-restart", on_playback_restart)
mp.register_event("end-file", on_end_file)
mp.register_event("shutdown", cleanup)
-- Handlers are registered: a launcher may now hand a new link to this window. mpv serves IPC
-- before scripts finish loading, and `script-message-to` succeeds even without a handler.
-- Failing (an mpv without `user-data`) is harmless: the launcher then treats the window as ready.
-- Publish the stream this window opens first: IPC reads run while this chunk is still running,
-- so a launcher that sees `ready` must also see the session it replaces (`path` is unset until
-- mpv opens the file), or it skips the `DELETE` and the engine session is left open.
if not IDLE_MODE then
    publish_current_stream(opts.reopen_url)
end
pcall(mp.set_property_native, "user-data/swarmplay/ready", true)
mp.observe_property("time-pos", "number", on_time_pos)
mp.observe_property("eof-reached", "bool", on_eof_reached)
mp.observe_property("paused-for-cache", "bool", on_paused_for_cache)

if DEBUG_ENABLED then
    stats_timer = mp.add_periodic_timer(STATS_INTERVAL_SECS, log_debug_stats)
end

-- Keep the window size and position the user has when playback starts or the stream changes:
-- by default mpv resizes the window to each video's native size (a 1080p stream would widen a
-- 960 px window to almost the whole screen). Set here rather than in mpv.conf because a system
-- mpv on Linux may predate the option; there the call fails quietly and nothing else changes.
-- `mp.set_property` returns true, or nil and an error; pcall guards against a raised error.
local call_ok, set_ok, set_err = pcall(mp.set_property, "auto-window-resize", "no")
if not (call_ok and set_ok) then
    mp.msg.verbose("[window] this mpv cannot keep the window size: " .. tostring(call_ok and set_err or set_ok))
end

-- The launcher verified /healthz before starting mpv; without a status URL there is nothing
-- else to wait for, so never trip the "engine failed to start" startup timeout.
engine_healthy = not has_status_url()
if IDLE_MODE then
    mp.msg.info("[idle] window is waiting for a link")
    show_idle_hint()
else
    show_status(peers_line(tr("connecting"), 0), false)
    schedule_polling(POLL_INTERVAL_SECS)
    poll_status()
end

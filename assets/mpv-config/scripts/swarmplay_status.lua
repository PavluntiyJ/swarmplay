-- Swarmplay connection, prebuffering, stream-drop reconnect, and debug telemetry script for mpv.
-- Polls Outpace's /streams/ace/<id>/status (or compat stat_url) asynchronously,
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
    stall_reopen_secs = 20,
    retry_interval_secs = 4.0,
    poll_interval_secs = 1.0,
}
options.read_options(opts, "swarmplay")

-- Not launched by Swarmplay (no engine URLs at all): stay out of the way.
if (not opts.status_url or opts.status_url == "") and (not opts.reopen_url or opts.reopen_url == "") then
    return
end

local function has_status_url()
    return opts.status_url ~= nil and opts.status_url ~= ""
end

local ERROR_MESSAGES = {
    no_peers = "No peers found for this stream.",
    unresolvable = "Stream not found or unavailable.",
    not_found = "Stream not found or unavailable.",
    protected = "Encrypted or restricted streams are not supported.",
    network = "Network or catalog error. Check your connection.",
    capacity = "Engine is busy. Please retry.",
    no_space = "Not enough free disk space.",
}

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
local RECONNECT_TIMEOUT_SECS = math.max(tonumber(opts.reconnect_timeout_secs) or 180.0, 0.5)
local POLL_INTERVAL_SECS = math.max(tonumber(opts.poll_interval_secs) or 1.0, 0.1)
local WATCHDOG_INTERVAL_SECS = (POLL_INTERVAL_SECS < 1.0) and POLL_INTERVAL_SECS or math.max(POLL_INTERVAL_SECS, 5.0)
local DEBUG_ENABLED = (tonumber(opts.debug) or 0) == 1

local overlay = mp.create_osd_overlay("ass-events")
overlay.res_x = 1280
overlay.res_y = 720

-- Retry button hit-box in virtual 1280x720 ASS coordinates.
local RETRY_BTN = { x1 = 32, y1 = 84, x2 = 212, y2 = 126 }

local state = "connecting" -- "connecting" | "playing" | "reconnecting" | "failed"
local start_time = mp.get_time()
local reconnect_started = nil
local last_reopen_at = 0
local engine_healthy = false
local saw_active_status = false
local shutting_down = false
local poll_in_flight = false
local poll_timer = nil
local stats_timer = nil
local rebuffer_count = 0
local last_paused_for_cache = false
local last_known_peers = 0
local initial_stream_url = nil
local retry_bindings_active = false
local stall_started = nil
local stall_timer = nil
-- Start of the current visible wait (stall or reconnect), shown as "... 45 s" in the overlay.
local waiting_since = nil
-- Bumped on every stream switch so late HTTP callbacks for the previous stream are ignored.
local generation = 0

local function waiting_seconds()
    local since = waiting_since or reconnect_started or mp.get_time()
    return math.max(0, math.floor(mp.get_time() - since))
end

local function waiting_text()
    return string.format(
        "Stream interrupted, waiting for data... %d s, peers: %d",
        waiting_seconds(),
        last_known_peers
    )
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

local function ass_escape(text)
    return tostring(text)
        :gsub("\\", "\\\\")
        :gsub("{", "\\{")
        :gsub("}", "\\}")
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
    local escaped = ass_escape(text)
    if is_error then
        local button_ass = ""
        if state == "failed" then
            button_ass = string.format(
                "\n{\\an7\\pos(%d,%d)\\fs22\\bord2\\shad1\\c&H202020&\\3c&HFFFFFF&\\4c&HE0E0E0&} [ Retry ] ",
                RETRY_BTN.x1,
                RETRY_BTN.y1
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
    if poll_timer then
        poll_timer:kill()
        poll_timer = nil
    end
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
    mp.remove_key_binding("swarmplay-retry-mouse")
end

local function map_error_code(code)
    if type(code) == "string" and ERROR_MESSAGES[code] then
        return ERROR_MESSAGES[code]
    end
    return "Engine failed to start the stream."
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

local function run_curl_async(url, callback)
    mp.command_native_async({
        name = "subprocess",
        args = {
            "curl",
            "-sS",
            "--max-time", "2",
            "-w", "\n%{http_code}",
            url,
        },
        playback_only = false,
        capture_stdout = true,
        capture_stderr = true,
    }, callback)
end

local function trigger_reopen(reason, force_now)
    if shutting_down then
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

local function give_up(message)
    if shutting_down or state == "failed" then
        return
    end
    state = "failed"
    stop_polling()
    mp.msg.warn("[reconnect] gave up; showing retry prompt: " .. tostring(message))
    show_status(message .. "\nPress R or click [ Retry ] to reconnect.", true)

    if not retry_bindings_active then
        retry_bindings_active = true
        mp.add_forced_key_binding("r", "swarmplay-retry-lower", function()
            manual_retry()
        end)
        mp.add_forced_key_binding("R", "swarmplay-retry-upper", function()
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
            if vx >= RETRY_BTN.x1 and vx <= (RETRY_BTN.x2 + 24) and vy >= (RETRY_BTN.y1 - 8) and vy <= (RETRY_BTN.y2 + 12) then
                manual_retry()
            end
        end)
    end
end

function manual_retry()
    if shutting_down then
        return
    end
    remove_retry_bindings()
    state = "reconnecting"
    reconnect_started = mp.get_time()
    last_reopen_at = 0
    saw_active_status = false
    show_status("Reconnecting... peers: " .. tostring(last_known_peers), false)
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
        stall_started = nil
        schedule_polling(POLL_INTERVAL_SECS)
        mp.msg.info(string.format("[reconnect] %s (peers=%d)", reason, last_known_peers))
    end
    -- Only the first drop reopens immediately; repeated end-file/eof events while already
    -- reconnecting (e.g. the engine refusing the URL instantly) honor RETRY_INTERVAL_SECS.
    reopen_immediately = reopen_immediately and first_transition
    show_status(waiting_text(), false)
    if reconnect_started and (mp.get_time() - reconnect_started) >= RECONNECT_TIMEOUT_SECS then
        give_up("Stream timed out while waiting for data.")
        return
    end
    trigger_reopen(reason, reopen_immediately)
end

local function waiting_label()
    if state == "reconnecting" then
        return string.format("Stream interrupted, waiting for data... %d s,", waiting_seconds())
    end
    return "Connecting..."
end

local function handle_native_payload(data)
    if type(data) ~= "table" then
        return
    end

    local peers = tonumber(data.peers) or last_known_peers or 0
    last_known_peers = peers

    if data.phase == "failed" or (data.error ~= nil) then
        local code = nil
        if type(data.error) == "table" then
            code = data.error.code
        end
        if FATAL_CODES[code] then
            give_up(map_error_code(code))
            return
        end
        if state == "reconnecting" then
            if reconnect_started and (mp.get_time() - reconnect_started) >= RECONNECT_TIMEOUT_SECS then
                give_up(map_error_code(code))
                return
            end
            show_status(string.format("Stream interrupted (%s) Retrying... peers: %d", map_error_code(code), peers), false)
            trigger_reopen("engine phase failed", false)
            return
        end
        if state == "playing" then
            enter_reconnecting("engine reported error mid-playback", true)
            return
        end
        give_up(map_error_code(code))
        return
    end

    if state == "playing" then
        return
    end

    local phase = data.phase
    if phase == "buffering" then
        local prebuffer_ms = math.max(tonumber(opts.prebuffer_ms) or 30000, 1)
        local buffer_ms = tonumber(data.buffer_ms) or 0
        local pct = math.min(100, math.max(0, math.floor((buffer_ms / prebuffer_ms) * 100)))
        show_status(string.format("%s peers: %d, buffer: %d%%", waiting_label(), peers, pct), false)
    else
        show_status(string.format("%s peers: %d", waiting_label(), peers), false)
    end

    if state == "reconnecting" and (phase == "connecting" or phase == "buffering" or phase == "playing") then
        trigger_reopen("status phase=" .. tostring(phase), false)
    end
end

local function handle_compat_payload(data)
    if type(data) ~= "table" then
        return
    end

    if data.error ~= nil then
        local code = nil
        if type(data.error) == "table" then
            code = data.error.code
        end
        if state == "reconnecting" then
            show_status(string.format("Stream interrupted (%s) Retrying...", map_error_code(code)), false)
            trigger_reopen("compat error", false)
            return
        end
        give_up(map_error_code(code))
        return
    end

    local resp = data.response
    if type(resp) ~= "table" then
        if state ~= "playing" then
            show_status(waiting_label() .. " peers: 0", false)
        end
        return
    end

    if resp.error ~= nil then
        local code = nil
        if type(resp.error) == "table" then
            code = resp.error.code
        end
        give_up(map_error_code(code))
        return
    end

    local status = resp.status
    if status == "err" or status == "failed" then
        if state == "reconnecting" then
            trigger_reopen("compat status failed", false)
            return
        end
        if state == "playing" then
            enter_reconnecting("compat status failed mid-playback", true)
            return
        end
        give_up("Engine failed to start the stream.")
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
            string.format("%s peers: %d, %d KiB/s", waiting_label(), peers, math.floor(speed_down)),
            false
        )
    else
        show_status(string.format("%s peers: %d", waiting_label(), peers), false)
    end

    if state == "reconnecting" then
        trigger_reopen("compat status=" .. tostring(status), false)
    end
end

local function check_startup_or_reconnect_timeout()
    if state == "failed" or shutting_down then
        return
    end
    if state == "reconnecting" and reconnect_started then
        if (mp.get_time() - reconnect_started) >= RECONNECT_TIMEOUT_SECS then
            give_up("Stream interrupted (reconnect timeout).")
        end
        return
    end
    if engine_healthy or state == "playing" then
        return
    end
    if (mp.get_time() - start_time) >= STARTUP_TIMEOUT_SECS then
        give_up("Engine failed to start.")
    end
end

function poll_status()
    if shutting_down or state == "failed" or poll_in_flight then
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
            trigger_reopen("no status url", false)
        end
        return
    end

    poll_in_flight = true
    local poll_generation = generation
    run_curl_async(opts.status_url, function(success, result, _err)
        poll_in_flight = false
        if shutting_down or state == "failed" or poll_generation ~= generation then
            return
        end

        if not success or not result or result.status ~= 0 then
            if state == "connecting" and not engine_healthy and opts.health_url and opts.health_url ~= "" then
                run_curl_async(opts.health_url, function(h_ok, h_res, _h_err)
                    if shutting_down or state ~= "connecting" or poll_generation ~= generation then
                        return
                    end
                    if h_ok and h_res and h_res.status == 0 then
                        local _, h_code = split_http_response(h_res.stdout)
                        if h_code and h_code >= 200 and h_code < 500 then
                            engine_healthy = true
                            show_status("Connecting... peers: 0", false)
                            return
                        end
                    end
                    check_startup_or_reconnect_timeout()
                end)
                return
            end
            check_startup_or_reconnect_timeout()
            return
        end

        local body, http_code = split_http_response(result.stdout)
        if not http_code or http_code == 0 then
            check_startup_or_reconnect_timeout()
            return
        end

        engine_healthy = true

        if http_code == 404 then
            if state == "playing" and saw_active_status then
                mp.msg.info("[reconnect] status returned 404 mid-playback; reopening engine session")
                enter_reconnecting("status 404 mid-playback", true)
            elseif state == "reconnecting" then
                if reconnect_started and (mp.get_time() - reconnect_started) >= RECONNECT_TIMEOUT_SECS then
                    give_up("Stream session closed and did not recover.")
                else
                    show_status(waiting_text(), false)
                    trigger_reopen("status 404", false)
                end
            else
                -- Before initial playback starts, /status can briefly return 404 (or always 404 for 302 Origin HLS).
                show_status("Connecting... peers: 0", false)
            end
            return
        end

        if http_code >= 200 and http_code < 300 and body ~= "" then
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
            if FATAL_CODES[code] then
                give_up(map_error_code(code))
            elseif state == "reconnecting" then
                check_startup_or_reconnect_timeout()
                trigger_reopen("http " .. tostring(http_code), false)
            else
                give_up(map_error_code(code))
            end
        end
    end)
end

local function mark_playing()
    if shutting_down then
        return
    end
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

local function on_time_pos(_name, value)
    if value ~= nil and value >= 0 and not mp.get_property_bool("eof-reached", false) then
        if state ~= "playing" then
            mark_playing()
        end
    end
end

local function on_eof_reached(_name, reached)
    if reached and not shutting_down and state ~= "failed" then
        enter_reconnecting("eof-reached", true)
    end
end

local function on_end_file(event)
    if shutting_down or state == "failed" then
        return
    end
    if event and (event.reason == "eof" or event.reason == "error") then
        enter_reconnecting("end-file:" .. tostring(event.reason), true)
    end
end

local function stop_stall_timer()
    if stall_timer then
        stall_timer:kill()
        stall_timer = nil
    end
    stall_started = nil
end

local function check_stall()
    if shutting_down or state ~= "playing" or not stall_started then
        stop_stall_timer()
        return
    end
    local stalled_for = mp.get_time() - stall_started
    if stalled_for >= STALL_REOPEN_SECS then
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
            ass_escape(waiting_text())
        )
        overlay:update()
    end
end

local function on_paused_for_cache(_name, buffering)
    local now_buffering = buffering == true
    if now_buffering and not last_paused_for_cache and state == "playing" then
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
    stop_polling()
    stop_stall_timer()
    if stats_timer then
        stats_timer:kill()
        stats_timer = nil
    end
    remove_retry_bindings()
    clear_overlay()
end

-- Expose the engine URL being served so a later launcher can close the previous engine session
-- even while mpv idles between reconnect attempts (`path` is unset then). Requires mpv >= 0.36.
function publish_current_stream(url)
    pcall(mp.set_property_native, "user-data/swarmplay/stream_url", url or "")
end

-- Single-window mode: a second `swarmplay <link>` launcher sends
--   script-message-to swarmplay_status swarmplay-switch <stream> <status> <reopen> <health> <api_mode>
-- over mpv's JSON IPC. Reset all per-stream state, then replace the playing file.
local function on_switch(stream_url, status_url, reopen_url, health_url, api_mode)
    if shutting_down or not stream_url or stream_url == "" then
        return
    end
    generation = generation + 1
    mp.msg.info("[switch] replacing stream in the existing window")
    opts.status_url = status_url or ""
    opts.reopen_url = reopen_url or ""
    if health_url and health_url ~= "" then
        opts.health_url = health_url
    end
    opts.api_mode = (api_mode == "compat") and "compat" or "native"

    stop_stall_timer()
    remove_retry_bindings()
    state = "connecting"
    start_time = mp.get_time()
    reconnect_started = nil
    waiting_since = nil
    last_reopen_at = 0
    engine_healthy = not has_status_url()
    saw_active_status = false
    poll_in_flight = false
    last_known_peers = 0
    last_paused_for_cache = false
    initial_stream_url = stream_url
    publish_current_stream(stream_url)

    show_status("Connecting... peers: 0", false)
    schedule_polling(POLL_INTERVAL_SECS)
    mp.commandv("loadfile", stream_url, "replace")
    mp.set_property_bool("pause", false)
end

mp.register_script_message("swarmplay-switch", on_switch)
mp.register_event("file-loaded", on_file_loaded)
mp.register_event("playback-restart", on_playback_restart)
mp.register_event("end-file", on_end_file)
mp.register_event("shutdown", cleanup)
mp.observe_property("time-pos", "number", on_time_pos)
mp.observe_property("eof-reached", "bool", on_eof_reached)
mp.observe_property("paused-for-cache", "bool", on_paused_for_cache)

if DEBUG_ENABLED then
    stats_timer = mp.add_periodic_timer(STATS_INTERVAL_SECS, log_debug_stats)
end

-- The launcher verified /healthz before starting mpv; without a status URL there is nothing
-- else to wait for, so never trip the "engine failed to start" startup timeout.
engine_healthy = not has_status_url()
publish_current_stream(opts.reopen_url)
show_status("Connecting... peers: 0", false)
schedule_polling(POLL_INTERVAL_SECS)
poll_status()

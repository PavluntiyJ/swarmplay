-- Swarmplay connection and prebuffering status overlay for mpv.
-- Polls Outpace's /streams/ace/<id>/status (or compat stat_url) asynchronously
-- while playback starts, rendering an ASS OSD status overlay and clearing it
-- once video/audio playback begins.

local mp = require("mp")
local options = require("mp.options")
local utils = require("mp.utils")

local opts = {
    status_url = "",
    health_url = "",
    prebuffer_ms = 30000,
    api_mode = "native",
}
options.read_options(opts, "swarmplay")

-- Exit cleanly when invoked without a Swarmplay status URL.
if not opts.status_url or opts.status_url == "" then
    return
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

local STARTUP_TIMEOUT_SECS = 30
local POLL_INTERVAL_SECS = 1.0

local overlay = mp.create_osd_overlay("ass-events")
overlay.res_x = 1280
overlay.res_y = 720

local start_time = mp.get_time()
local engine_healthy = false
local playback_started = false
local terminal_failure = false
local shutting_down = false
local poll_in_flight = false
local poll_timer = nil

local function ass_escape(text)
    return tostring(text)
        :gsub("\\", "\\\\")
        :gsub("{", "\\{")
        :gsub("}", "\\}")
end

local function show_status(text, is_error)
    if shutting_down or playback_started then
        return
    end
    local escaped = ass_escape(text)
    if is_error then
        overlay.data = string.format(
            "{\\an7\\pos(32,28)\\fs26\\bord2.5\\shad1\\c&H6B6BFF&\\3c&H101010&}%s",
            escaped
        )
    else
        overlay.data = string.format(
            "{\\an7\\pos(32,28)\\fs24\\bord2\\shad1\\c&HFFFFFF&\\3c&H101010&}%s",
            escaped
        )
    end
    overlay:update()
end

local function clear_overlay()
    if overlay then
        overlay:remove()
    end
end

local function stop_polling()
    if poll_timer then
        poll_timer:kill()
        poll_timer = nil
    end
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

local function fail_and_stop(message)
    terminal_failure = true
    stop_polling()
    show_status(message, true)
end

local function handle_native_payload(data)
    if type(data) ~= "table" then
        return
    end

    if data.phase == "failed" or (data.error ~= nil) then
        local code = nil
        if type(data.error) == "table" then
            code = data.error.code
        end
        fail_and_stop(map_error_code(code))
        return
    end

    local peers = tonumber(data.peers) or 0
    local phase = data.phase

    if phase == "buffering" then
        local prebuffer_ms = math.max(tonumber(opts.prebuffer_ms) or 30000, 1)
        local buffer_ms = tonumber(data.buffer_ms) or 0
        local pct = math.min(100, math.max(0, math.floor((buffer_ms / prebuffer_ms) * 100)))
        show_status(string.format("Connecting... peers: %d, buffer: %d%%", peers, pct), false)
    else
        show_status(string.format("Connecting... peers: %d", peers), false)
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
        fail_and_stop(map_error_code(code))
        return
    end

    local resp = data.response
    if type(resp) ~= "table" then
        show_status("Connecting... peers: 0", false)
        return
    end

    if resp.error ~= nil then
        local code = nil
        if type(resp.error) == "table" then
            code = resp.error.code
        end
        fail_and_stop(map_error_code(code))
        return
    end

    local status = resp.status
    if status == "err" or status == "failed" then
        fail_and_stop("Engine failed to start the stream.")
        return
    end

    local peers = tonumber(resp.peers) or 0
    local speed_down = tonumber(resp.speed_down) or 0

    if speed_down > 0 then
        show_status(
            string.format("Connecting... peers: %d, %d KiB/s", peers, math.floor(speed_down)),
            false
        )
    else
        show_status(string.format("Connecting... peers: %d", peers), false)
    end
end

local function check_startup_timeout()
    if engine_healthy or playback_started or terminal_failure or shutting_down then
        return
    end
    if (mp.get_time() - start_time) >= STARTUP_TIMEOUT_SECS then
        fail_and_stop("Engine failed to start.")
    end
end

local function poll_status()
    if shutting_down or playback_started or terminal_failure or poll_in_flight then
        return
    end

    poll_in_flight = true
    run_curl_async(opts.status_url, function(success, result, _err)
        if shutting_down or playback_started or terminal_failure then
            poll_in_flight = false
            return
        end

        if not success or not result or result.status ~= 0 then
            if not engine_healthy and opts.health_url and opts.health_url ~= "" then
                run_curl_async(opts.health_url, function(h_ok, h_res, _h_err)
                    poll_in_flight = false
                    if shutting_down or playback_started or terminal_failure then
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
                    check_startup_timeout()
                end)
                return
            end

            poll_in_flight = false
            check_startup_timeout()
            return
        end

        poll_in_flight = false
        local body, http_code = split_http_response(result.stdout)

        if not http_code or http_code == 0 then
            check_startup_timeout()
            return
        end

        -- Any HTTP response from the loopback engine proves the process is up.
        engine_healthy = true

        if http_code == 404 then
            -- Before playback starts, /status can briefly return 404 (or always 404
            -- for direct Origin HLS 302 redirects). Do not treat 404 as fatal.
            show_status("Connecting... peers: 0", false)
            return
        end

        if http_code >= 200 and http_code < 300 and body ~= "" then
            local data = utils.parse_json(body)
            if opts.api_mode == "compat" then
                handle_compat_payload(data)
            else
                handle_native_payload(data)
            end
        elseif http_code == 422 or http_code == 503 or http_code == 507 then
            local data = (body ~= "") and utils.parse_json(body) or nil
            if type(data) == "table" and type(data.error) == "table" then
                fail_and_stop(map_error_code(data.error.code))
            elseif http_code == 503 then
                fail_and_stop(map_error_code("capacity"))
            elseif http_code == 507 then
                fail_and_stop(map_error_code("no_space"))
            else
                fail_and_stop("Engine failed to start the stream.")
            end
        end
    end)
end

local function on_playback_started()
    if playback_started then
        return
    end
    playback_started = true
    stop_polling()
    clear_overlay()
end

local function on_time_pos(_name, value)
    if value ~= nil and value >= 0 then
        on_playback_started()
    end
end

local function cleanup()
    shutting_down = true
    stop_polling()
    clear_overlay()
end

mp.register_event("playback-restart", on_playback_started)
mp.observe_property("time-pos", "number", on_time_pos)
mp.register_event("shutdown", cleanup)

show_status("Connecting... peers: 0", false)
poll_timer = mp.add_periodic_timer(POLL_INTERVAL_SECS, poll_status)
poll_status()

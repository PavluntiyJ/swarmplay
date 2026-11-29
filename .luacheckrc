std = "luajit"

-- mpv exposes `mp` (and `mp.*` modules) to user scripts; `swarmplay_status.lua`
-- also checks `table.unpack or unpack` for Lua 5.2+ mpv builds.
read_globals = {
    "mp",
    table = { fields = { unpack = {} } },
}

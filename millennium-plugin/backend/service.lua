-- Finding, starting and talking to the `unlink` program.

local millennium = require("millennium")
local utils      = require("utils")
local fs         = require("fs")

local M = {}

local defaults = {
    start_with_steam = true,
    refresh_hz = 72,     -- 72, 80, 90 or 120
    video_mbps = 0,      -- 0: the driver's default
    binary = "",         -- empty: search (see M.binary)
}

function M.setting(key)
    local value = millennium.config.get(key)
    if value == nil then
        return defaults[key]
    end
    return value
end

function M.set_setting(key, value)
    if defaults[key] == nil then
        return false
    end
    return millennium.config.set(key, value) == true
end

-- POSIX single-quote quoting for the shell.
local function q(s)
    return "'" .. tostring(s):gsub("'", "'\\''") .. "'"
end

-- True when `path` is Unlink's server: its `ctl status` prints the service's JSON. This matters
-- because coreutils also ships a program called `unlink` (it deletes files), so a PATH search or
-- /usr/bin would find the wrong one. Two operands make coreutils refuse without touching anything.
local function is_unlink_server(path)
    if not fs.exists(path) then
        return false
    end
    local out = utils.exec(q(path) .. " ctl status 2>/dev/null")
    return out ~= nil and out:find('{"running":', 1, true) ~= nil
end

-- The `unlink` server program: the configured path, $UNLINK_BIN, one shipped next to the plugin
-- (bin/unlink), then ~/.local/share/unlink/bin/unlink. PATH is deliberately not searched.
local found_binary = nil
function M.binary()
    if found_binary and fs.exists(found_binary) then
        return found_binary
    end
    found_binary = nil
    local candidates = {}
    local configured = M.setting("binary")
    if configured and configured ~= "" then
        table.insert(candidates, configured)
    end
    local env = utils.getenv("UNLINK_BIN")
    if env and env ~= "" then
        table.insert(candidates, env)
    end
    local backend = utils.get_backend_path()
    if backend then
        table.insert(candidates, backend .. "/../bin/unlink")
    end
    local data = utils.getenv("XDG_DATA_HOME")
    local home = utils.getenv("HOME")
    if data and data:sub(1, 1) == "/" then
        table.insert(candidates, data .. "/unlink/bin/unlink")
    elseif home then
        table.insert(candidates, home .. "/.local/share/unlink/bin/unlink")
    end
    for _, path in ipairs(candidates) do
        if is_unlink_server(path) then
            found_binary = path
            return path
        end
    end
    return nil
end

-- Runs `unlink ctl <request>` and returns its one JSON line (or nil).
function M.ctl(request)
    local bin = M.binary()
    if not bin then
        return nil
    end
    local out = utils.exec(q(bin) .. " ctl " .. request .. " 2>/dev/null")
    if not out then
        return nil
    end
    out = utils.trim(out)
    if out == "" then
        return nil
    end
    return out
end

function M.running()
    local status = M.ctl("status")
    return status ~= nil and status:find('"running":true', 1, true) ~= nil
end

-- Starts the service in the background (its own session, so it outlives this call). Output goes
-- nowhere: the service never prints the pairing code, but nothing it prints is kept either.
function M.start()
    local bin = M.binary()
    if not bin then
        return false, "the Unlink server program was not found (see the plugin README)"
    end
    if M.running() then
        return true, "already running"
    end
    local args = " service --refresh-hz " .. tostring(math.floor(tonumber(M.setting("refresh_hz")) or 72))
    local mbps = math.floor(tonumber(M.setting("video_mbps")) or 0)
    if mbps > 0 then
        args = args .. " --video-mbps " .. tostring(mbps)
    end
    utils.exec("setsid -f " .. q(bin) .. args .. " </dev/null >/dev/null 2>&1")
    for _ = 1, 20 do
        utils.sleep(100)
        if M.running() then
            return true, "started"
        end
    end
    return false, "the server did not start (run `unlink service` in a terminal to see why)"
end

function M.stop()
    M.ctl("stop")
end

return M

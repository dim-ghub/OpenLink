-- Functions the panel calls. Each returns a JSON string the panel parses.

local json    = require("json")
local service = require("service")

local NOT_RUNNING = '{"running":false}'

local function ctl(request)
    return service.ctl(request) or NOT_RUNNING
end

---@ffi
---The service's state, as `openlink ctl status` prints it.
---@return string
function GetStatus()
    return ctl("status")
end

---@ffi
---Let a new headset pair for a few minutes (the code is confirmed on the headset).
---@return string
function Pair()
    return ctl("pair")
end

---@ffi
---Stop letting a new headset pair.
---@return string
function CancelPairing()
    return ctl("cancel")
end

---@ffi
---Start the server (or report that it runs).
---@return string
function StartServer()
    local ok, why = service.start()
    return json.encode({ ok = ok, message = why })
end

---@ffi
---Stop the server, then start it again with the current settings.
---@return string
function RestartServer()
    service.stop()
    local ok, why = false, "the server did not stop"
    for _ = 1, 30 do
        if not service.running() then
            ok, why = service.start()
            break
        end
        require("utils").sleep(100)
    end
    return json.encode({ ok = ok, message = why })
end

---@ffi
---Stop the server.
---@return string
function StopServer()
    service.stop()
    return NOT_RUNNING
end

---@ffi
---The plugin's settings and where the program was found.
---@return string
function GetSettings()
    return json.encode({
        start_with_steam = service.setting("start_with_steam"),
        refresh_hz = service.setting("refresh_hz"),
        binary = service.setting("binary"),
        found = service.binary() or "",
    })
end

---@ffi
---Changes one setting. The server picks it up when it next starts.
---@param key string
---@param value any
---@return boolean
function SetSetting(key, value)
    return service.set_setting(key, value)
end

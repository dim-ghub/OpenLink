-- OpenLink for Millennium: starts `openlink service` when Steam starts and stops it when Steam closes,
-- and relays the panel's requests (pair, confirm, ...) to it through `openlink ctl`.
--
-- The pairing code only passes through here on its way to the panel: it is never logged.

local logger     = require("logger")
local millennium = require("millennium")

require("rpc")

local service = require("service")

local function on_load()
    logger:info("OpenLink plugin loaded")
    if service.setting("start_with_steam") then
        local ok, why = service.start()
        if ok and why == "already running" then
            -- A plugin reload loads the new copy before the old copy's on_unload stops the server.
            require("utils").sleep(1000)
            ok, why = service.start()
        end
        if ok then
            logger:info("OpenLink server: " .. why)
        else
            logger:warn("OpenLink server not started: " .. why)
        end
    else
        logger:info("OpenLink server not started: start with Steam is off")
    end
    millennium.ready()
end

local function on_unload()
    -- Steam is closing or the plugin was disabled. A force-quit Steam skips this; the service then
    -- keeps running until `openlink ctl stop`; the next Steam start finds it running and keeps it.
    service.stop()
    logger:info("OpenLink plugin unloaded")
end

return {
    on_load = on_load,
    on_unload = on_unload,
}

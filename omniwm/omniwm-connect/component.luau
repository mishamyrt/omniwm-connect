local MINT = "#75e3a8"
local CORAL = "#ff907c"
local LOW = 20

-- OmniWM preserves nested JSON nulls as truthy userdata.
local function optional(value)
    return if value == json.null then nil else value
end

local function barIcon(name, props)
    props = props or {}
    props.image = omniwm.asset("@self/assets/" .. name .. ".png")
    props.w, props.h = 16, 18
    return ui.image(props)
end

local function deviceButton(device, notes, showName)
    local help = { device.name }
    for _, sim in optional(device.networks) or {} do
        local name = optional(sim.name) or (optional(sim.slot) and "SIM " .. sim.slot) or "SIM"
        local kind = sim.networkType == "Unknown" and "" or (" · " .. sim.networkType)
        table.insert(help, name .. kind .. " · " .. tostring(sim.signalStrength) .. "/4")
    end
    for _, note in notes do
        if note.device == device.id then
            table.insert(help, note.app .. " · " .. note.title)
            if note.text ~= "" then table.insert(help, note.text) end
            break
        end
    end
    table.insert(help, "Click to open the menu")
    if device.canRing then
        table.insert(help, "Right-click to ring the phone")
    end

    local battery = optional(device.battery)
    local icon = "default"
    if device.charging then
        icon = if battery and battery >= 80 then "battery_charged" else "battery_charging"
    elseif battery and battery <= LOW then
        icon = "battery_low"
    end
    local button = {
        key = device.id,
        gap = 4,
        help = table.concat(help, "\n"),
        onClick = ui.popout,
        onPress = function(_, event)
            if event.phase == "down" then
                omniwm.run("shell trigger omniwm-connect select " .. device.id)
            end
        end,
        barIcon(icon),
    }
    if device.canRing then
        button.onRightClick = function()
            omniwm.provider.send("ring", { device = device.id })
        end
    end
    if showName then
        table.insert(button, ui.text{ text = device.name, size = 12, color = "#ffffff" })
    end
    return ui.row(button)
end

local function bar(ctx)
    local provider = ctx.instance.provider
    local state = provider.state
    if not state.connected then
        return barIcon("not_connected", {
            help = provider.error or (provider.status == "not_approved" and "Approve the provider in OmniWM" or "OmniWM Connect is offline") })
    end
    local online = {}
    for _, device in state.devices or {} do
        if device.online and device.paired then table.insert(online, device) end
    end
    if #online == 0 then
        return barIcon("not_connected", {
            help = "Search for KDE Connect devices",
            onClick = function() omniwm.provider.send("discover", {}) end })
    end
    local row = { gap = 10 }
    for _, device in online do
        table.insert(row, deviceButton(device, state.notifications or {}, #online > 1))
    end
    return ui.row(row)
end

local function header(device)
    local battery = optional(device.battery)
    local low = battery and battery <= LOW and not device.charging
    local accent = if low then CORAL else MINT
    local status = if device.charging then "Charging" elseif low then "Low Battery" else "Connected"
    local height = math.round(43 * (battery or 0) / 100)
    local phone = {
        w = 29, h = 48, radius = 7, border = "foreground/0.8", borderWidth = 1, fill = "foreground/0.08",
        ui.box{ w = 24, h = height, dy = (43 - height) / 2, radius = math.min(5, height / 2), fill = accent },
        ui.box{ w = 11, h = 3.5, dy = -17, radius = 2, fill = "#162528" },
        ui.box{ w = 13, h = 1.5, dy = 18, radius = 1, fill = "#16252899" },
    }
    if device.charging then
        table.insert(phone, ui.symbol{ name = "bolt.fill", size = 15, color = "#103a2c" })
    end
    return ui.row{ w = 282, h = 50, gap = 14,
        ui.stack(phone),
        ui.column{ grow = 1, center = false, gap = 4,
            ui.text{ text = device.name, size = 18, weight = "semibold", maxWidth = 144, lines = 1 },
            ui.row{ gap = 6,
                ui.box{ w = 7, h = 7, radius = 4, fill = accent },
                ui.text{ text = status, size = 12, color = "secondaryForeground" } } },
        ui.text{ text = if battery then battery .. "%" else "—",
            size = 27, style = "rounded", weight = "bold" } }
end

local function networkRows(device)
    local rows = { w = 282, gap = 8 }
    local networks = optional(device.networks)
    for index, sim in networks or {} do
        local bars = { gap = 1.5, help = "Signal " .. sim.signalStrength .. "/4" }
        for i = 1, 4 do
            local height = 1 + 3 * i
            table.insert(bars, ui.stack{ w = 3, h = 13,
                ui.box{ w = 3, h = height, dy = (13 - height) / 2, radius = 1,
                    fill = if i <= sim.signalStrength then "foreground" else "foreground/0.2" } })
        end
        local name = optional(sim.name) or "Mobile network"
        if #networks > 1 then name = "SIM " .. (optional(sim.slot) or index) .. " · " .. name end
        table.insert(rows, ui.row{ w = 282, h = 20, gap = 12,
            ui.stack{ w = 18, ui.row(bars) },
            ui.text{ text = name, size = 13, maxWidth = 165, lines = 1, grow = 1 },
            ui.text{ text = if sim.networkType == "Unknown" then "—" else sim.networkType,
                size = 12, weight = "semibold", color = "secondaryForeground" } })
    end
    if not networks or #networks == 0 then
        local message = if networks then "No active SIMs"
            elseif device.supportsConnectivity then "Mobile network data unavailable"
            else "Phone isn’t sharing network data"
        table.insert(rows, ui.row{ w = 282, h = 20, gap = 12,
            ui.stack{ w = 18, ui.symbol{ name = "antenna.radiowaves.left.and.right.slash", size = 13 } },
            ui.text{ text = message, size = 13, color = "secondaryForeground" } })
    end
    table.insert(rows, ui.row{ w = 282, h = 20, gap = 12,
        ui.stack{ w = 18, ui.symbol{ name = "network", size = 13, color = "secondaryForeground" } },
        ui.text{ text = "Local IP", size = 13, color = "secondaryForeground", grow = 1 },
        ui.text{ text = optional(device.address) or "—", style = "mono", size = 12, maxWidth = 180, lines = 1 } })
    return ui.column(rows)
end

local function actions(device)
    local function button(action, label, icon)
        local ring = action == "ring"
        local enabled = not ring or device.canRing
        local color = if ring and enabled then "#103a2c" else "foreground"
        local content = { gap = 6, ui.symbol{ name = icon, size = if ring then 26 else 19, weight = "medium", color = color } }
        if ring then
            table.insert(content, ui.text{ text = label, size = 14, weight = "semibold", color = color })
        end
        local props = {
            key = action, w = if ring then 178 else 42, h = 42, radius = 13,
            fill = if ring and enabled then MINT else "foreground/0.1",
            help = if enabled then label else "Ring Phone unavailable",
            opacity = if enabled then 1 else 0.45,
            ui.row(content),
        }
        if enabled then
            props.cursor = "pointer"
            props.pressScale = 0.95
            props.hover = if ring then "#90edba" else "foreground/0.18"
            props.onClick = function()
                omniwm.provider.send(action, { device = device.id })
            end
        end
        return ui.stack(props)
    end
    return ui.row{ gap = 10,
        button("ring", "Ring Phone", "bell.and.waves.left.and.right"),
        button("refresh", "Refresh", "arrow.clockwise"),
        button("settings", "Open Settings", "gearshape") }
end

local function panel(ctx)
    local state = ctx.instance.provider.state
    if not state.connected then return ui.text{ text = "OmniWM Connect is offline" } end
    local device
    for _, candidate in state.devices or {} do
        if candidate.online and candidate.paired and (not ctx.view.props.device or candidate.id == ctx.view.props.device) then
            device = candidate
            break
        end
    end
    if not device then return ui.text{ text = "Phone disconnected" } end
    return ui.column{ w = 282, gap = 17,
        header(device),
        ui.box{ w = 282, h = 1, fill = "foreground/0.13" },
        networkRows(device),
        ui.box{ w = 282, h = 1, fill = "foreground/0.13" },
        actions(device) }
end

return { views = { bar = bar, panel = panel } }

-- Run with luau tests/widget.luau
local views = require("../omniwm/omniwm-connect/component").views
local env = getfenv(views.bar)
local function element(props) return props end
env.json = { null = newproxy() }
env.ui = { image = element, box = element, column = element, row = element, stack = element, symbol = element, text = element, popout = "toggle" }
local sent, selected
env.omniwm = {
    asset = element,
    provider = { send = function(action, args) sent = { action, args.device } end },
    run = function(command) selected = command end,
}

local phone = { id = "b", name = "Pixel", paired = true, online = true, battery = 20, notifications = 1 }
local state = { connected = true, devices = {
    { id = "a", name = "Other", paired = true, online = true, notifications = 0 },
    phone,
} }
local ctx = { instance = { provider = { state = state } }, view = { props = { device = "b" } } }
local button = views.bar(ctx)[2]
assert(button[1].image == "@self/assets/battery_low.png" and #button == 2)
button.onPress(ctx, { phase = "down" })
assert(selected == "shell trigger omniwm-connect select b" and button.onClick == "toggle")

local panel = views.panel(ctx)
assert(panel[1][2][1].text == "Pixel" and panel[1][3].text == "20%")
assert(panel[1][2][2][2].text == "Low Battery" and not panel[5][1].onClick)
phone.battery, phone.networks, phone.address = env.json.null, env.json.null, env.json.null
phone.supportsConnectivity = true
assert(views.bar(ctx)[2][1].image == "@self/assets/default.png")
panel = views.panel(ctx)
assert(panel[1][3].text == "—" and panel[1][2][2][2].text == "Connected")
assert(panel[3][1][2].text == "Mobile network data unavailable" and panel[3][2][3].text == "—")
phone.networks = {}
assert(views.panel(ctx)[3][1][2].text == "No active SIMs")
phone.networks = { { name = env.json.null, slot = env.json.null, signalStrength = 0, networkType = "Unknown" } }
assert(views.bar(ctx)[2].help:find("SIM"))
assert(views.panel(ctx)[3][1][2].text == "Mobile network")
phone.battery = 20
phone.canRing = true
phone.charging = true
assert(views.bar(ctx)[2][1].image == "@self/assets/battery_charging.png")
phone.battery = 80
assert(views.bar(ctx)[2][1].image == "@self/assets/battery_charged.png")
phone.networks = { { name = "One", signalStrength = 3, networkType = "LTE" },
    { slot = 2, name = "Two", signalStrength = 0, networkType = "Unknown" } }
panel = views.panel(ctx)
assert(panel[1][2][2][2].text == "Charging" and panel[3][2][2].text == "SIM 2 · Two")
for i, command in { "ring", "refresh", "settings" } do
    panel[5][i].onClick()
    assert(sent[1] == command and sent[2] == "b")
end
phone.online = false
assert(views.panel(ctx).text == "Phone disconnected")
state.devices = { phone }
assert(views.bar(ctx).image == "@self/assets/not_connected.png")
state.connected = false
assert(views.panel(ctx).text == "OmniWM Connect is offline")

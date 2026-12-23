function render(ctx)
    if ctx.data.island then return ui.box{ w = 0, h = 0 } end
    return ui.component{ id = "phone", view = "bar" }
end

function trigger(ctx, event)
    if event.name == "select" then ctx.state.device = event.value end
end

function popout(ctx)
    return ui.column{ w = 316, pad = 17, radius = 24, material = "glass",
        ui.component{ id = "phone", view = "panel", w = 282, props = { device = ctx.state.device } } }
end

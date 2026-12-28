-- Slipstream Omarchy / Hyprland floating Command Wing, 32-Canvas Overlay, and Stop bindings
-- Copy or include in ~/.config/hypr/bindings.lua (adapted from saadkamal/opensky MIT rules)

hl.window_rule({
    name = "slipstream-command-wing",
    match = { title = "^Slipstream Command Wing$" },
    float = true,
    pin = true,
    move = { "monitor_w * 0.5 - window_w * 0.5", 16 },
})

hl.window_rule({
    name = "slipstream-vector-overlay",
    match = { title = "^Slipstream Overlay$" },
    float = true,
    pin = true,
    no_focus = true,
    no_initial_focus = true,
    move = { 0, 0 },
    size = { "monitor_w", "monitor_h" },
})

-- Global summon & hard emergency stop shortcuts
hl.bind("SUPER ALT, S", "exec, slipstream --toggle")
hl.bind("SUPER ALT, Escape", "exec, slipstream --stop")

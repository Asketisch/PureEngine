-- Hello 3D (Lua). Mesh3d needs the asset server (headless/windowed): `pure run --headless --frames 30`. This init spawns Transform + a script component so `pure test` (no-render) passes; add Mesh3d/MeshMaterial3d<StandardMaterial> for rendering.
engine.on("init", function()
  engine.world.spawn({ components = { Name = "cube", Transform = { translation = { 0, 1, 0 } }, Health = { hp = 100 } } })
end)
engine.on("update", function(ev) engine.log.info("frame " .. tostring(ev.frame)) end)

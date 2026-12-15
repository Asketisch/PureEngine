-- Hello 2D (Lua). Drive with: pure run --headless --frames 30
engine.on("init", function()
  engine.world.spawn({ components = { Name = "hero", Transform = { translation = { 0, 0, 0 } }, Sprite = { color = "#4da3ff" } } })
end)
engine.on("update", function(ev) engine.log.info("frame " .. tostring(ev.frame)) end)

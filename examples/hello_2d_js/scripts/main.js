// Hello 2D (JS). Drive with: pure run --headless --frames 30
engine.on("init", () => {
  engine.world.spawn({ components: { Name: "hero", Transform: { translation: [0, 0, 0] }, Sprite: { color: "#4da3ff" } } });
});
engine.on("update", (ev) => { engine.log.info("frame " + ev.frame); });

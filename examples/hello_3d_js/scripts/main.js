// Hello 3D (JS). Mesh3d needs the asset server (headless/windowed): `pure run --headless --frames 30`. This init spawns Transform + a script component so `pure test` (no-render) passes; add Mesh3d/MeshMaterial3d<StandardMaterial> for rendering.
engine.on("init", () => {
  engine.world.spawn({ components: { Name: "cube", Transform: { translation: [0, 1, 0] }, Health: { hp: 100 } } });
});
engine.on("update", (ev) => { engine.log.info("frame " + ev.frame); });

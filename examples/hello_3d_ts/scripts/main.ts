// Hello 3D (TS). Mesh3d needs the asset server (headless/windowed). This init spawns Transform + a script component so `pure test` (no-render) passes; add Mesh3d/MeshMaterial3d<StandardMaterial> for rendering.
interface UpdateEv { frame: number }
engine.on("init", (): void => {
  engine.world.spawn({ components: { Name: "cube", Transform: { translation: [0, 1, 0] }, Health: { hp: 100 } } });
});
engine.on("update", (ev: UpdateEv) => { engine.log.info("frame " + ev.frame); });

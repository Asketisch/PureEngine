// Hello 2D (TS). Types: run `pure types` to generate pureengine.d.ts.
interface UpdateEv { frame: number }
engine.on("init", (): void => {
  engine.world.spawn({ components: { Name: "hero", Transform: { translation: [0, 0, 0] }, Sprite: { color: "#4da3ff" } } });
});
engine.on("update", (ev: UpdateEv) => { engine.log.info("frame " + ev.frame); });

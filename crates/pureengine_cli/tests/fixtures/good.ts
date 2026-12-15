/// <reference path="./pureengine.d.ts" />
// Positive fixture: must type-check against the generated declarations.
engine.on("init", (): void => {
  const hero = engine.world.spawn({
    components: {
      Name: "hero",
      Transform: { translation: [0, 0, 0], rotation: { euler_deg: [0, 90, 0] } },
      Sprite: { color: "#4da3ff", flip_x: true },
      Mesh3d: "cube",
      // Script component: unknown names are plain JSON (Components index signature).
      Health: { hp: 100 },
    },
  });
  engine.log.info("hero=" + hero.entity);
});
engine.on("update", (ev: { frame: number }) => {
  engine.log.info("frame " + ev.frame);
});
const q = engine.world.query({ with: ["Name"], limit: 10 });
const n: number = q.count;
const firstName: string | null | undefined = q.matches[0]?.name;
engine.app.quit({ code: 0 });
engine.log.tail({ min_level: "debug" });
engine.script.eval({ code: "return 1", language: "ts" });
void n;
void firstName;
// Non-featured components now have field-level types too.
engine.world.spawn({ components: { AmbientLight: { color: "#ffffff", brightness: 80 }, PointLight: { intensity: 1000, range: 20 }, Msaa: "Sample4", Visibility: "Hidden", Node: { position_type: "Absolute" } } });

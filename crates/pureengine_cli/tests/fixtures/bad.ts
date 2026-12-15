/// <reference path="./pureengine.d.ts" />
// Negative fixture: every line must be rejected by tsc. If a line stops erroring,
// the generated declarations lost precision — that is the regression this guards.
engine.world.spawn({});
engine.world.spawn({ components: 42 });
engine.world.query({ limit: "ten" });
engine.log.tail({ min_level: "loud" });
engine.script.eval({ code: "1", language: "rust" });
engine.script.eval({});
engine.world.get({ entity: true });
// Component field precision:
engine.world.spawn({ components: { Transform: { translation: "east" } } });
engine.world.spawn({ components: { Transform: { translation: [0, 0] } } });
engine.world.spawn({ components: { Sprite: { flip_x: "yes" } } });
engine.world.spawn({ components: { Sprite: { color: 12345 } } });
engine.world.spawn({ components: { Name: 42 } });
engine.world.spawn({ components: { Mesh3d: 42 } });
engine.world.spawn({ components: { Transform: { bogus_field: 1 } } });
engine.world.spawn({ components: { AmbientLight: { brightness: "bright" } } });
engine.world.spawn({ components: { AmbientLight: { bogus: 1 } } });
engine.world.spawn({ components: { Msaa: "Sample16" } });
engine.world.spawn({ components: { PointLight: { intensity: "high" } } });
engine.render.set_clear_color({ color: 12345 });

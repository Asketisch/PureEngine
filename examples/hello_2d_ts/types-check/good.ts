// Regenerate declarations into this folder's parent: `pure types --out .`
// from the project root, then run: tsc --noEmit types-check/good.ts
/// <reference path="../pureengine.d.ts" />
engine.on("init", (): void => {
  engine.world.spawn({
    components: { Name: "hero", Transform: { translation: [0, 0, 0] } },
  });
});

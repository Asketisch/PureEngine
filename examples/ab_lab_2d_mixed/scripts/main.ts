import { engine } from "pureengine";

// Core gameplay stays completely decoupled from `experiments/active/`.
engine.flow.stage("combat.resolve_kill", () => {
  engine.on("combat:enemy_killed", () => {
    engine.log.info("core combat kill resolved");
  });
});

engine.on("init", () => {
  engine.log.info("ab_lab_2d_mixed core ready");
});

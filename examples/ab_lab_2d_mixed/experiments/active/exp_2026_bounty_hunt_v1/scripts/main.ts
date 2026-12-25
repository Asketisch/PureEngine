import { engine } from "pureengine";

engine.on("combat:enemy_killed", () => {
  engine.world.get({ entity: "0v0", components: ["Transform"] });
  engine.world.spawn({ components: { BountyMark: { active: true } } });
  engine.emit("slot.match.side_quest:completed", {});
});

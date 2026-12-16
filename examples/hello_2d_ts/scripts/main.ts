export {};
// Move with WASD or arrows, collect the gold square, and use Reset to start again.
let player: string, target: string, scoreLabel: string, resetButton: string;
let score = 0;
function place(entity: string, x: number, y: number) { engine.world.set({entity, components:{Transform:{translation:[x,y,0]}}}); }
function reset() { score = 0; place(player, 0, 0); place(target, 120, 0); engine.world.set({entity:scoreLabel,components:{Text:'Score: 0'}}); }
engine.on('init', () => {
  const camera = engine.world.spawn({components:{Camera2d:{}}}).entity;
  player = engine.world.spawn({name:'player',components:{Transform:{translation:[0,0,0]},Sprite:{color:'#4da3ff',custom_size:[40,40]},PureCollider2d:{size:[40,40]}}}).entity;
  target = engine.world.spawn({name:'target',components:{Transform:{translation:[120,0,0]},Sprite:{color:'#ffcc33',custom_size:[28,28]},PureCollider2d:{size:[28,28]}}}).entity;
  scoreLabel = engine.ui.label({text:'Score: 0',position:[16,16],camera}).entity;
  engine.world.set({entity:scoreLabel,components:{Name:'score'}});
  resetButton = engine.ui.button({text:'Reset',position:[16,48],size:[100,40],camera}).entity;
  engine.world.set({entity:resetButton,components:{Name:'reset'}});
});
engine.on('update', ({dt}) => {
  const keys = engine.input.state().keys;
  const t = engine.world.get({entity:player,components:['Transform']}).components.Transform!.translation as [number, number, number];
  const dx = (keys.includes('KeyD') || keys.includes('ArrowRight') ? 1 : 0) - (keys.includes('KeyA') || keys.includes('ArrowLeft') ? 1 : 0);
  const dy = (keys.includes('KeyW') || keys.includes('ArrowUp') ? 1 : 0) - (keys.includes('KeyS') || keys.includes('ArrowDown') ? 1 : 0);
  place(player, Math.max(-350,Math.min(350,t[0]+dx*160*dt)), Math.max(-250,Math.min(250,t[1]+dy*160*dt)));
  if (engine.collision.overlap_2d({entity:player}).entities.includes(target)) {
    score += 1; engine.world.set({entity:scoreLabel,components:{Text:'Score: '+score}}); place(target,-120,0);
  }
});
engine.on('ui_click', ({entity}) => { if (entity === resetButton) reset(); });

export {};
// A rotating cube. Press Space to reverse its direction or use Reset.
let cube: string, label: string, resetButton: string;
let angle = 0, direction = 1;
engine.on('init', () => {
  const camera = engine.world.spawn({components:{Camera3d:{},Transform:{translation:[0,2,5],rotation:{euler_deg:[-21.8,0,0]}}}}).entity;
  const mesh = engine.asset.create_mesh({shape:'cube'}).ref;
  const material = engine.asset.create_material_3d({base_color:'#4488ff'}).ref;
  cube = engine.world.spawn({name:'cube',components:{Mesh3d:mesh,'MeshMaterial3d<StandardMaterial>':material,Transform:{}}}).entity;
  engine.world.spawn({components:{DirectionalLight:{illuminance:10000},Transform:{rotation:{euler_deg:[-60,0,0]}}}});
  label = engine.ui.label({text:'Space: reverse',position:[16,16],camera}).entity;
  resetButton = engine.ui.button({text:'Reset',position:[16,48],size:[100,40],camera}).entity;
  engine.world.set({entity:resetButton,components:{Name:'reset'}});
});
engine.on('update', ({dt}) => { angle += direction * 45 * dt; engine.world.set({entity:cube,components:{Transform:{rotation:{euler_deg:[0,angle,0]}}}}); });
engine.on('key_down', ({key}) => { if (key === 'Space') { direction = -direction; engine.world.set({entity:label,components:{Text:'Direction: '+direction}}); } });
engine.on('ui_click', ({entity}) => { if (entity === resetButton) { angle=0; direction=1; } });

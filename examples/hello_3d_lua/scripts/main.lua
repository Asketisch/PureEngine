-- A rotating cube. Press Space to reverse its direction or use Reset.
local cube, label, reset_button
local angle, direction = 0, 1
engine.on('init',function()
  local camera=engine.world.spawn({components={Camera3d={},Transform={translation={0,2,5},rotation={euler_deg={-21.8,0,0}}}}}).id
  local mesh=engine.asset.create_mesh({shape='cube'})['ref']
  local material=engine.asset.create_material_3d({base_color='#4488ff'})['ref']
  cube=engine.world.spawn({name='cube',components={Mesh3d=mesh,['MeshMaterial3d<StandardMaterial>']=material,Transform={}}}).id
  engine.world.spawn({components={DirectionalLight={illuminance=10000},Transform={rotation={euler_deg={-60,0,0}}}}})
  label=engine.ui.label({text='Space: reverse',position={16,16},camera=camera}).entity
  reset_button=engine.ui.button({text='Reset',position={16,48},size={100,40},camera=camera}).entity
  engine.world.set({entity=reset_button,components={Name='reset'}})
end)
engine.on('update',function(ev) angle=angle+direction*45*ev.dt; engine.world.set({entity=cube,components={Transform={rotation={euler_deg={0,angle,0}}}}}) end)
engine.on('key_down',function(ev) if ev.key=='Space' then direction=-direction; engine.world.set({entity=label,components={Text='Direction: '..direction}}) end end)
engine.on('ui_click',function(ev) if ev.entity==reset_button then angle=0; direction=1 end end)

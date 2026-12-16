-- Move with WASD or arrows, collect the gold square, and use Reset.
local player, target, score_label, reset_button
local score = 0
local function place(entity, x, y) engine.world.set({entity=entity, components={Transform={translation={x,y,0}}}}) end
local function reset() score=0; place(player,0,0); place(target,120,0); engine.world.set({entity=score_label,components={Text='Score: 0'}}) end
engine.on('init', function()
  local camera=engine.world.spawn({components={Camera2d={}}}).id
  player=engine.world.spawn({name='player',components={Transform={translation={0,0,0}},Sprite={color='#4da3ff',custom_size={40,40}},PureCollider2d={size={40,40}}}}).id
  target=engine.world.spawn({name='target',components={Transform={translation={120,0,0}},Sprite={color='#ffcc33',custom_size={28,28}},PureCollider2d={size={28,28}}}}).id
  score_label=engine.ui.label({text='Score: 0',position={16,16},camera=camera}).entity
  engine.world.set({entity=score_label,components={Name='score'}})
  reset_button=engine.ui.button({text='Reset',position={16,48},size={100,40},camera=camera}).entity
  engine.world.set({entity=reset_button,components={Name='reset'}})
end)
local function has(keys, key) for _,v in ipairs(keys) do if v==key then return true end end return false end
engine.on('update',function(ev)
  local keys=engine.input.state().keys
  local t=engine.world.get({entity=player,components={'Transform'}}).components.Transform.translation
  local dx=(has(keys,'KeyD') or has(keys,'ArrowRight')) and 1 or 0
  dx=dx-((has(keys,'KeyA') or has(keys,'ArrowLeft')) and 1 or 0)
  local dy=(has(keys,'KeyW') or has(keys,'ArrowUp')) and 1 or 0
  dy=dy-((has(keys,'KeyS') or has(keys,'ArrowDown')) and 1 or 0)
  place(player,math.max(-350,math.min(350,t[1]+dx*160*ev.dt)),math.max(-250,math.min(250,t[2]+dy*160*ev.dt)))
  for _,id in ipairs(engine.collision.overlap_2d({entity=player}).entities) do
    if id==target then score=score+1; engine.world.set({entity=score_label,components={Text='Score: '..score}}); place(target,-120,0) end
  end
end)
engine.on('ui_click',function(ev) if ev.entity==reset_button then reset() end end)

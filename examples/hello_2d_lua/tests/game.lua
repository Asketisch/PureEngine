local player,target,label,reset_button,n=nil,nil,nil,nil,0
engine.on('init',function()
  local function id(name) local r=engine.world.query({name=name,components={'Name'}}); assert(r.count==1,'missing '..name); return r.matches[1].entity end
  player=id('player'); target=id('target'); label=id('score'); reset_button=id('reset')
  engine.input.key({key='KeyD'})
end)
engine.on('update',function()
  n=n+1
  if n==2 then
    local t=engine.world.get({entity=player,components={'Transform'}}).components.Transform.translation
    assert(t[1]>0,'player did not move'); engine.input.release_all(); engine.world.set({entity=target,components={Transform={translation=t}}})
  end
  if n==4 then
    local v=engine.world.get({entity=label,components={'Text'}}).components.Text
    assert(v=='Score: 1','score was not updated: '..tostring(v)); engine.ui.click({entity=reset_button})
  end
  if n==6 then assert(engine.world.get({entity=label,components={'Text'}}).components.Text=='Score: 0','reset failed') end
end)

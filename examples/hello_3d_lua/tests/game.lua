local cube,n,first=nil,0,nil
engine.on('init',function() local r=engine.world.query({name='cube',components={'Name'}}); assert(r.count==1,'missing cube'); cube=r.matches[1].entity end)
engine.on('update',function() n=n+1; local q=engine.world.get({entity=cube,components={'Transform'}}).components.Transform.rotation; if n==1 then first=q.y end; if n==4 then assert(q.y~=first,'cube did not rotate') end end)

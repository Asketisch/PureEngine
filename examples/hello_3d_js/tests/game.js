let cube, n=0, first;
engine.on('init',()=>{ const r=engine.world.query({name:'cube',components:['Name']}); if(r.count!==1) throw Error('missing cube'); cube=r.matches[0].entity; });
engine.on('update',()=>{ n++; const q=engine.world.get({entity:cube,components:['Transform']}).components.Transform.rotation; if(n===1) first=q.y; if(n===4 && q.y===first) throw Error('cube did not rotate'); });

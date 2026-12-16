export {};
let player: string, target: string, label: string, resetButton: string, n = 0;
engine.on('init', () => {
  function id(name: string) { const r=engine.world.query({name,components:['Name']}); if(r.count!==1) throw Error('missing '+name); return r.matches[0].entity; }
  player=id('player'); target=id('target'); label=id('score'); resetButton=id('reset');
  engine.input.key({key:'KeyD'});
});
engine.on('update', () => {
  n++;
  if (n===2) {
    const t=engine.world.get({entity:player,components:['Transform']}).components.Transform!.translation as [number, number, number];
    if(t[0]<=0) throw Error('player did not move');
    engine.input.release_all();
    engine.world.set({entity:target,components:{Transform:{translation:t}}});
  }
  if (n===4) {
    const value=engine.world.get({entity:label,components:['Text']}).components.Text;
    if(value!=='Score: 1') throw Error('score was not updated: '+value);
    engine.ui.click({entity:resetButton});
  }
  if (n===6 && engine.world.get({entity:label,components:['Text']}).components.Text!=='Score: 0') throw Error('reset failed');
});

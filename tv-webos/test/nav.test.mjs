import test from 'node:test';
import assert from 'node:assert/strict';
import nav from '../js/nav.js';

test('webOS key codes and browser keys', () => {
  const keys = [37,38,39,40,13,461,415,19,413,417,412,403,404,405,406];
  assert.deepEqual(keys.map(keyCode=>nav.action({keyCode})),
    'left up right down ok back play pause stop forward rewind red green yellow blue'.split(' '));
  assert.equal(nav.action({key:'Escape'}),'back');
  assert.equal(nav.action({key:'ArrowDown'}),'down');
  assert.equal(nav.action({key:'z'}),undefined);
  for(const [keyCode,key,cmd] of [[447,'AudioVolumeUp','volUp'],[448,'AudioVolumeDown','volDown'],
    [449,'AudioVolumeMute','mute'],[33,'PageUp','pageUp'],[34,'PageDown','pageDown']]) {
    assert.equal(nav.action({keyCode}),cmd);
    assert.equal(nav.action({key}),cmd);
  }
});

test('scaled TV navigation only focuses with preventScroll', t => {
  const nodes=[0,1].map(i=>({offsetWidth:80,getBoundingClientRect:()=>rect(i*100,0),
    focus(options){assert.deepEqual(options,{preventScroll:true});document.activeElement=this;}}));
  globalThis.document={activeElement:nodes[0]};
  t.after(()=>{delete globalThis.document});
  assert.equal(nav.move({querySelectorAll:()=>nodes},'right'),true);
  assert.equal(document.activeElement,nodes[1]);
});

test('search consumes spaces and deletes text before navigating back', () => {
  for (const event of [{keyCode:8},{key:'Backspace'}]) {
    assert.equal(nav.action(event,'АБ'),'delete');
    assert.equal(nav.action(event,''),'back');
    assert.equal(nav.action(event),'back');
  }
  for (const event of [{keyCode:32},{key:' '}]) {
    assert.equal(nav.action(event,''),'space');
    assert.equal(nav.action(event),'toggle');
  }
  assert.equal(nav.action({keyCode:461},'АБ'),'back');
});

test('library rows lead to tabs and pager without jumping pages, including short last pages', () => {
  const middle=(active,direction)=>nav.libraryTarget(active,direction,6,true,true,false);
  assert.equal(middle('row-0','up'),undefined);
  assert.equal(middle('row-5','down'),'nextPage');
  assert.equal(middle('nextPage','left'),'prevPage');
  assert.equal(middle('prevPage','right'),'nextPage');
  assert.equal(middle('prevPage','up'),'row-5');
  assert.equal(middle('nextPage','right'),'pageDown');
  assert.equal(middle('prevPage','left'),'pageUp');
  assert.equal(nav.libraryTarget('row-1','down',2,true,false,true),'prevPage');
  assert.equal(nav.libraryTarget('row-0','left',2,true,false,true),'shuffleAll');
  assert.equal(nav.libraryTarget('row-0','down',1,false,false,true),undefined);
});

const rect = (left,top,w=80,h=50) => ({left,top,right:left+w,bottom:top+h});
test('spatial focus honors rows and columns, including a wide field', () => {
  const grid = [rect(0,0),rect(100,0),rect(200,0),rect(0,70,280),rect(100,140)];
  assert.equal(nav.neighbor(grid,0,'right'),1);
  assert.equal(nav.neighbor(grid,1,'left'),0);
  assert.equal(nav.neighbor(grid,2,'down'),3);
  assert.equal(nav.neighbor(grid,3,'up'),1);
  assert.equal(nav.neighbor(grid,0,'up'),-1);
  assert.equal(nav.neighbor(grid,3,'left'),-1);
  assert.equal(nav.neighbor([],0,'up'),-1);
});
test('ties follow DOM order and a straight lane beats a diagonal', () => {
  const grid=[rect(0,0),rect(90,60),rect(90,60),rect(0,200)];
  assert.equal(nav.neighbor(grid,0,'right'),1);
  assert.equal(nav.neighbor(grid,0,'down'),3);
});

test('a wide input cannot skip the two audio modes below it', () => {
  const grid=[rect(0,0,824,86),rect(0,122,356,70),rect(376,122,448,70),rect(0,226,824,88)];
  assert.equal(nav.neighbor(grid,0,'down'),2);
  assert.equal(nav.neighbor(grid,3,'up'),2);
});

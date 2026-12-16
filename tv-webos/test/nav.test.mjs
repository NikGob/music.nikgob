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

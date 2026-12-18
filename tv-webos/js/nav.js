(function (root) {
  'use strict';
  const codes = {
    37: 'left', 38: 'up', 39: 'right', 40: 'down', 13: 'ok', 461: 'back', 27: 'back', 8: 'back',
    415: 'play', 19: 'pause', 413: 'stop', 417: 'forward', 412: 'rewind', 10252: 'toggle',
    403: 'red', 404: 'green', 405: 'yellow', 406: 'blue', 33: 'pageUp', 34: 'pageDown',
    176: 'next', 177: 'previous', 179: 'toggle', 32: 'toggle',
    447: 'volUp', 448: 'volDown', 449: 'mute'
  };
  const names = { ArrowLeft: 'left', ArrowRight: 'right', ArrowUp: 'up', ArrowDown: 'down',
    Enter: 'ok', Escape: 'back', Backspace: 'back', ' ': 'toggle', MediaPlayPause: 'toggle', MediaStop: 'stop',
    AudioVolumeUp: 'volUp', AudioVolumeDown: 'volDown', AudioVolumeMute: 'mute',
    PageUp: 'pageUp', PageDown: 'pageDown', ChannelUp: 'pageUp', ChannelDown: 'pageDown' };
  function action(event, searchQuery) {
    if (typeof searchQuery === 'string') {
      if (event.keyCode === 32 || event.key === ' ') return 'space';
      if (searchQuery && (event.keyCode === 8 || event.key === 'Backspace')) return 'delete';
    }
    return codes[event.keyCode] || names[event.key];
  }

  // Return a focus target or a page command. Other directions use spatial navigation.
  function libraryTarget(active, direction, count, previous, next, detail) {
    const last = 'row-' + (count - 1);
    if (active === last && direction === 'down' && (previous || next))
      return next ? 'nextPage' : 'prevPage';
    if (active === 'prevPage' || active === 'nextPage') {
      if (direction === 'up' && count) return last;
      if (direction === 'right' && next) return active === 'nextPage' ? 'pageDown' : 'nextPage';
      if (direction === 'left' && previous) return active === 'prevPage' ? 'pageUp' : 'prevPage';
    }
    if (detail && active.startsWith('row-') && direction === 'left') return 'shuffleAll';
  }

  const vectors = { left: [-1, 0], right: [1, 0], up: [0, -1], down: [0, 1] };
  // Prefer overlapping lanes, then the nearest edge and centre in DOM order.
  function neighbor(rects, index, direction) {
    if (!rects[index] || !vectors[direction]) return -1;
    const [dx, dy] = vectors[direction];
    const a = rects[index];
    let best = Infinity, chosen = -1;
    rects.forEach((b, i) => {
      const x = (b.left + b.right - a.left - a.right) / 2;
      const y = (b.top + b.bottom - a.top - a.bottom) / 2;
      if (x * dx + y * dy <= 1) return;
      const gapX = Math.max(b.left - a.right, a.left - b.right);
      const gapY = Math.max(b.top - a.bottom, a.top - b.bottom);
      const side = dx ? gapY : gapX;
      const forward = dx ? gapX : gapY;
      if (forward < -2 && side >= 0) return;
      const cross = Math.abs(dx ? y : x);
      const score = side < 0 ? Math.max(0, forward) + cross * 0.12 :
        10000 + side * 3 + Math.max(0, forward) + cross * 0.6;
      if (score < best) { best = score; chosen = i; }
    });
    return chosen;
  }

  function move(scope, direction) {
    const nodes = Array.from(scope.querySelectorAll('button:enabled,input:enabled')).filter(el => el.offsetWidth);
    const i = nodes.indexOf(document.activeElement);
    const next = i < 0 ? 0 : neighbor(nodes.map(n => n.getBoundingClientRect()), i, direction);
    if (!nodes[next]) return false;
    const el = nodes[next];
    el.focus({ preventScroll: true });
    return true;
  }
  const nav = { action, neighbor, move, libraryTarget };
  if (typeof module !== 'undefined') module.exports = nav;
  else root.TVNav = nav;
})(globalThis);

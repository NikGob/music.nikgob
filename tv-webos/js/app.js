(function () {
  'use strict';
  const $ = sel => document.querySelector(sel);
  const main = $('main'), drawer = $('aside'), tv = $('#tv');
  const esc = value => String(value == null ? '' : value).replace(/&/g, '&amp;')
    .replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const paths = {
    pc: 'M3 4H21V16H3ZM12 16V20M7 20H17',
    pi: 'M3 4H21V11H3ZM3 13H21V20H3ZM7 7.5H8M7 16.5H8',
    phone: 'M7 2H17Q19 2 19 4V20Q19 22 17 22H7Q5 22 5 20V4Q5 2 7 2ZM11 18H13',
    guest: 'M12 2L21 6V11Q21 18 12 22Q3 18 3 11V6ZM8 12L11 15L16 9',
    settings: 'M3 7H8M14 7H21M3 17H12M18 17H21M8 7a3 3 0 1 0 6 0a3 3 0 1 0 -6 0M12 17a3 3 0 1 0 6 0a3 3 0 1 0 -6 0',
    search: 'M17 17L22 22M19 11a8 8 0 1 0 -16 0a8 8 0 1 0 16 0',
    right: 'M5 12H20M14 5L21 12L14 19', left: 'M19 12H4M10 5L3 12L10 19',
    play: 'M6 3L20 12L6 21Z', paused: 'M7 4H10V20H7ZM14 4H17V20H14Z',
    previous: 'M18 5L8 12L18 19ZM5 5V19', next: 'M6 5L16 12L6 19ZM19 5V19',
    note: 'M9 17V5L20 3V15M9 17a3 3 0 1 1 -6 0a3 3 0 1 1 6 0M20 15a3 3 0 1 1 -6 0a3 3 0 1 1 6 0',
    queue: 'M3 6H21M3 12H21M3 18H14', tv: 'M2 4H22V18H2ZM8 21H16',
    remote: 'M3 9H7L13 4V20L7 15H3ZM17 9Q20 12 17 15M20 6Q25 12 20 18',
    shuffle: 'M3 6H5C12 6 12 18 19 18H21M18 15L21 18L18 21M3 18Q7 18 10 14M14 9Q16 6 21 6M18 3L21 6L18 9',
    dim: 'M20 16A9 9 0 0 1 8 4A9.5 9.5 0 1 0 20 16Z',
    lang: 'M22 12a10 10 0 1 1 -20 0a10 10 0 1 1 20 0M2 12H22M12 2Q3 12 12 22Q21 12 12 2',
    lock: 'M5 10H19V21H5ZM8 10V7a4 4 0 0 1 8 0V10M12 15V17',
    stop: 'M5 5H19V19H5Z'
  };
  const icon = key => '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="' + paths[key] + '"/></svg>';
  const button = (cmd, label, cls = '', title = '') => '<button data-do="' + esc(cmd) + '" class="' + cls +
    '"' + (title ? ' aria-label="' + esc(title) + '"' : '') + '>' + label + '</button>';
  const time = ms => Math.floor(ms / 60000) + ':' + String(Math.floor(ms / 1000) % 60).padStart(2, '0');
  const PAGE = 6;
  let prefs = {};
  try { prefs = JSON.parse(localStorage.getItem('tv1')) || {}; } catch (_) {}
  let lang = prefs.lang === 'en' ? 'en' : 'ru', slot = prefs.slot || 'pc';
  let api, player, remote = false, session = false, view, history = [], draft, searchLang;
  let revision = 0, attempt = 0, timer, idle, queuePage, queueRevision = 0, queueRows;
  let lyrics = [], lastLine, shownId, lyricPage = 0, previewTimer;
  let seed = [], playlists = [], picks = [], page, rows = [], pending = false;
  const t = key => translate(key, lang);
  const name = item => item.id === 'liked' ? t('liked') : item.title || item.name;
  const artist = item => (item.artists || []).join(', ');
  const scope = () => drawer.hidden ? tv : drawer;
  function focus(cmd) {
    const target = Array.from(scope().querySelectorAll('[data-do]')).find(el => el.dataset.do === cmd);
    if (target) target.focus({ preventScroll: true });
    else if (scope().querySelector('button')) scope().querySelector('button').focus();
  }
  function toast(msg) {
    clearTimeout(timer);
    $('#toast').textContent = msg;
    $('#toast').hidden = false;
    timer = setTimeout(() => { $('#toast').hidden = true; }, 4200);
  }
  const fail = e => toast(t(e.code) || t('error') + ' ' + (e.status || ''));
  function save() {
    prefs.lang = lang;
    try { localStorage.setItem('tv1', JSON.stringify(prefs)); } catch (_) { toast(t('storage')); }
  }
  function resize() {
    tv.style.transform = 'scale(' + Math.min(innerWidth / 1920, innerHeight / 1080) + ')';
  }
  function wake() {
    clearTimeout(idle);
    tv.classList.remove('dim');
    if (view && view.type === 'now') idle = setTimeout(() => tv.classList.add('dim'), 90000);
  }
  function vinyl() {
    return '<div class="art"><div class="orbit"></div><div class="record"><div class="label">' +
      '<img src="assets/mark.svg" alt=""></div></div><i>✦</i><i>✦</i><i>✦</i></div>';
  }
  function cover(item, cls = '') {
    const src = api.cover(item);
    const hue = String(item.id || name(item)).split('').reduce((n,c) => n + c.charCodeAt(0), 0) % 5;
    return '<span class="cover tone' + hue + ' ' + cls + '">' + icon('note') +
      (src ? '<img decoding="async" alt="" src="' + esc(src) + '">' : '') + '</span>';
  }
  document.addEventListener('error', e => {
    if (e.target.matches && e.target.matches('.cover img')) e.target.remove();
  }, true);

  function chrome() {
    document.documentElement.lang = lang;
    const setup = view.type === 'setup';
    const brand = '<div class="brand"><img src="assets/mark.svg" alt="">music<span>.nikgob</span></div>';
    const badge = '<span class="guest">' + icon('guest') + t('guest') + '</span>';
    $('header').innerHTML = brand + (setup ? badge + button('lang', icon('lang') +
      (lang === 'ru' ? 'Русский' : 'English'), 'language') :
      '<nav>' + ['home', 'library', 'search', 'now'].map(key => button(key,
        (key === 'search' ? icon('search') : '') + t(key), view.type === key ? 'selected' : '')).join('') +
      '</nav>' + badge + button('setup', icon('settings'), 'circle', t('settings')));
    $('footer').innerHTML = setup ?
      '<span>← ↑ ↓ →</span> &nbsp; ' + t('choose') + '　 <span>OK</span> &nbsp; ' + t('edit') +
      '<b></b>↩ &nbsp;' + t('back') :
      ['home','search','queue','settings'].map((key,i) => '<span><i class="c' + i + '"></i>' + t(key) + '</span>').join('') +
      '<b></b><span id="connection">' + (player && player.offline ? t('offline') : '') +
      '</span>' + icon(remote ? 'remote' : 'tv') + t(remote ? 'remote' : 'tv');
  }

  function go(next, replace = false) {
    if (view && !replace) {
      view.focus = document.activeElement.dataset.do;
      history.push(view);
      if (history.length > 10) history.shift();
    }
    view = next;
    render();
  }

  function back() {
    if (!drawer.hidden) return closeQueue();
    if (history.length) return go(history.pop(), true);
    if (player && view.type !== 'home') return home();
    if (window.webOS && webOS.platformBack) webOS.platformBack();
    else if (window.PalmSystem) window.close();
  }

  function render() {
    ++attempt;
    ++revision;
    clearTimeout(previewTimer);
    lyrics = [];
    queueRows = rows = picks = [];
    page = null;
    pending = false;
    drawer.hidden = true;
    drawer.innerHTML = '';
    tv.className = view.type;
    wake();
    chrome();
    main.innerHTML = '';
    switch (view.type) {
      case 'setup': setup(); break;
      case 'home': renderHome(); break;
      case 'search': keyboard(); break;
      case 'library': library(); break;
      case 'now': now(); break;
    }
  }

  function chooseSlot(key) {
    slot = key;
    view.focus = prefs[key] ? 'connect' : 'host';
    draft = Object.assign({ host: '', token: '', remote: false }, prefs[key]);
    render();
  }
  function setup() {
    if (!draft) draft = Object.assign({ host: '', token: '', remote: false }, prefs[slot]);
    const field = (key, symbol, hint) => '<label>' + t(key) + '<span>' + icon(symbol) +
      '<input readonly autocomplete="off" spellcheck="false" data-do="' + key + '" type="' +
      (key === 'token' ? 'password' : 'text') + '" placeholder="' + hint + '" maxlength="128"></span></label>';
    main.innerHTML = '<section class="poster">' + vinyl() + '<p>' + t('privacy') + '</p></section>' +
      '<section class="form"><h1>' + t('connect') + '</h1><p>' + t('intro') + '</p><div class="slots">' +
      ['pc','pi','phone'].map(k => button('slot-' + k, icon(k) + t(k) + (prefs[k] ? ' •' : ''),
        k === slot ? 'selected' : '')).join('') + '</div>' + field('host', 'tv', '192.168.1.10:47210') +
      field('token', 'lock', 'nk_…') + '<div class="modes">' +
      ['tv', 'remote'].map(k => button(k, icon(k) + t(k), (k === 'remote') === draft.remote ? 'selected' : '')).join('') +
      '</div><div class="actions">' + button('connect', t('test') + icon('right'), 'primary') +
      (prefs[slot] ? button('forget', t('forget')) : '') + '</div></section>';
    $('[data-do=host]').value = draft.host;
    $('[data-do=token]').value = draft.token;
    focus(view.focus || (prefs[slot] ? 'connect' : 'host'));
  }

  function readDraft() {
    draft.host = $('[data-do=host]').value.trim();
    draft.token = $('[data-do=token]').value.trim();
  }

  async function connect() {
    readDraft();
    if (pending) return;
    const id = ++attempt;
    pending = true;
    $('[data-do=connect]').textContent = t('checking');
    try {
      const client = new TVApi.Api(draft.host, draft.token);
      const state = await client.connect(draft.remote);
      if (id !== attempt) return;
      if (player) player.close();
      api = client;
      remote = draft.remote;
      prefs[slot] = Object.assign({}, draft);
      prefs.slot = slot;
      save();
      draft = null;
      seed = [];
      playlists = [];
      session = false;
      player = new TVPlayer.Player(api, remote, changed, fail);
      if (remote) player.follow(state);
      home();
    } catch (e) {
      if (id !== attempt) return;
      pending = false;
      $('[data-do=connect]').textContent = t('test');
      fail(e);
    }
  }

  function home() {
    history = [];
    go({ type: 'home', kind: 'album', offset: 0 }, true);
  }
  function unique(items, key) {
    const seen = new Set();
    return items.filter(item => {
      const id = key(item);
      if (!id || seen.has(id)) return false;
      seen.add(id);
      return true;
    });
  }
  async function loadPicks() {
    const client = api;
    if (playlists.length || seed.length) return;
    const all = await client.playlists();
    const first = all.find(p => p.id === 'liked' && p.track_count) || all.find(p => p.track_count);
    const tracks = first ? (await client.detail('playlist', first.id, 0, 48)).items : [];
    if (client !== api) return;
    playlists = all;
    seed = tracks;
  }
  function collection(kind) {
    if (kind === 'playlist') return playlists;
    if (kind === 'artist') return unique(seed.flatMap(item => item.artists.map(n => ({name:n}))), x => x.name);
    if (kind === 'album') return unique(seed.filter(x => x.album_id).map(x =>
      ({id:x.album_id, title:x.album, artists:x.artists, cover:x.cover})), x => x.id);
    return seed;
  }
  function tabs(kinds) {
    return '<div class="tabs">' + kinds.map(k =>
      button('kind-' + k, t(k), k === view.kind ? 'selected' : '')).join('') + '</div>';
  }
  function loadingError(e) {
    main.innerHTML = '<div class="center"><h2>' + esc(t(e.code) || t('error')) + '</h2>' +
      button('retry', t('retry'), 'primary') + '</div>';
    focus('retry');
  }
  async function renderHome() {
    const id = revision;
    main.innerHTML = '<div class="center">' + t('loading') + '</div>';
    try {
      await loadPicks();
      if (id !== revision) return;
      if (!collection(view.kind).length && !view.manual) view.kind = 'playlist';
      picks = collection(view.kind).slice(0, 5);
      const mix = seed.some(x => x.local) && playlists.some(p => p.id === 'liked' && p.track_count);
      main.innerHTML = '<section class="hero">' + vinyl() + '<div class="kicker">' + icon('shuffle') +
        t('mixes') + '</div><h1>' + (remote ? t('wave') : mix ? t('mix') : t('pick')) + '</h1>' +
        button('mix', icon('play') + (remote || !seed.length ? t(remote ? 'play' : 'search') : t('shuffle')), 'primary') +
        (remote ? button('part', t('parts')[view.part || 0], 'part') + button('cycle', '›', 'circle', t('next')) : '') +
        '</section><div class="section"><h2>' + t('pick') + '</h2>' + tabs(['album','playlist','artist']) +
        button('browse', icon('right'), 'circle', t('library')) + '</div><div class="cards">' +
        picks.map((x,i) => button('pick-' + i, cover(x) + '<strong>' + esc(name(x)) + '</strong>' +
          '<small>' + esc(artist(x)) + '</small>', 'card')).join('') +
        (!picks.length ? button('browse', t('search') + icon('right')) : '') + '</div>';
      focus(view.focus || 'mix');
    } catch (e) { if (id === revision) loadingError(e); }
  }
  function browse(kind, query = '', detail = null) {
    go({type:'library', kind, query, detail, offset:0});
  }
  function openItem(item, kind) {
    if (kind === 'artist' && !item.id) return browse('artist', item.name);
    browse(kind, '', item);
  }
  function pager(offset, more) {
    return '<div class="pager">' + (offset ? button('prevPage', icon('left'), 'circle', t('previous')) : '') +
      '<span>' + t('page') + ' ' + (1 + offset / PAGE) + '</span>' +
      (more ? button('nextPage', icon('right'), 'circle', t('next')) : '') + '</div>';
  }
  function row(item, index, prefix, isTrack, active) {
    const subtitle = artist(item) || (item.track_count != null ? t('track') + ' · ' + item.track_count : '');
    return button(prefix + index, '<span class="num">' + (active ? icon('play') :
      (prefix === 'row-' ? index + view.offset + 1 : index + 1)) + '</span><strong>' +
      esc(name(item)) + '</strong><small>' + esc(subtitle) + '</small>' +
      (isTrack ? '<span>' + (!remote && !item.local ? icon('remote') : item.duration_ms ? time(item.duration_ms) : '') +
      '</span>' : icon('right')), 'row' + (active ? ' active' : ''));
  }

  async function fetchPage(v, offset, limit = PAGE) {
    if (v.detail) return api.detail(v.kind, v.detail.id, offset, limit);
    if (v.query) return api.search(v.query, v.kind, offset, limit);
    await loadPicks();
    const all = collection(v.kind);
    return { items:all.slice(offset, offset + limit), more:offset + limit < all.length };
  }

  async function library() {
    const id = revision;
    const { detail, kind, query, offset } = view;
    rows = [];
    page = null;
    main.innerHTML = '<div class="section"><h2>' + esc(detail ? name(detail) : query || t('library')) +
      '</h2>' + (detail ? '' : tabs(['track','album','artist','playlist'])) +
      button('filter', icon('search') + t('filter')) + '</div><div class="results">' + t('loading') + '</div>';
    focus('filter');
    try {
      const result = await fetchPage(view, offset);
      if (revision !== id) return;
      page = result;
      rows = page.items;
      const isTrack = !!detail || kind === 'track';
      $('.results').innerHTML = '<section class="preview"></section><section class="list">' +
        rows.map((item, i) => row(item, i, 'row-', isTrack, player.current && player.current.id === item.id)).join('') +
        (!rows.length ? '<h2>' + t('empty') + '</h2>' + button('search', t('search'), 'primary') : '') +
        pager(offset, page.more) + '</section>';
      const target = view.focus || (rows.length ? 'row-0' : 'filter');
      if (!target.startsWith('row-')) preview(0);
      focus(target);
    } catch (e) { if (id === revision) loadingError(e); }
  }

  function preview(i) {
    const item = rows[i] || view.detail;
    if (!item || !$('.preview')) return;
    $('.preview').innerHTML = cover(item, 'big') + '<h2>' + esc(name(item)) + '</h2><p>' + esc(artist(item)) + '</p>' +
      (view.detail && remote ? button('all', icon('play') + t('playAll'), 'primary') : '');
  }

  function stepPage(step) {
    if (view.type !== 'library' || !page || (step > 0 ? !page.more : !view.offset)) return;
    view.offset += step * PAGE;
    view.focus = step > 0 ? 'row-0' : 'row-5';
    render();
  }

  function keyboard() {
    const keys = Array.from(searchLang === 'ru' ? 'АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ' : 'ABCDEFGHIJKLMNOPQRSTUVWXYZ');
    const letters = keys.concat(Array.from('0123456789-')).map((k,i) => button('key-' + k, k, 'key')).join('');
    main.innerHTML = '<section class="keyboard"><h1>' + t('search') + '</h1><div class="query"></div>' +
      tabs(['track','album','artist','playlist']) + '<div class="letters">' + letters + '</div><div class="actions">' +
      button('layout', searchLang === 'ru' ? 'ABC' : 'АБВ') + button('space', t('space')) +
      button('delete','⌫') + button('clear',t('clear')) + button('find', icon('search') + t('find'), 'primary') +
      '</div></section>';
    showQuery();
    focus(view.focus || 'key-' + keys[0]);
  }
  function showQuery() {
    $('.query').textContent = view.query || t('query');
    $('.query').classList.toggle('hint', !view.query);
  }
  function search(kind = 'track', query = '') {
    searchLang = lang;
    go({ type:'search', kind, query });
  }

  function startRows(i) {
    const v = Object.assign({}, view);
    if (!remote && !rows[i].local) return fail({ code: 'noFile' });
    let offset = v.offset + rows.length;
    const more = page.more ? async () => {
      const result = await fetchPage(v, offset, 24);
      offset += result.items.length;
      return result;
    } : null;
    playList(rows, i, more);
  }

  function playList(items, i, more) {
    if (remote) return hostPlay('track', items[i].id);
    session = true;
    player.start(items, i, more);
    openNow();
  }
  async function hostPlay(kind, id) {
    const p = player;
    const rev = revision;
    const ok = await p.send('play', {kind, id});
    if (ok && p === player) {
      session = true;
      if (rev === revision) openNow();
    }
  }
  function mix() {
    if (remote) return hostPlay('wave');
    if (!seed.length) return search();
    const tracks = seed.filter(x => x.local);
    if (!tracks.length) return fail({code:'noFile'});
    for (let i = tracks.length - 1; i > 0; --i) {
      const j = Math.floor(Math.random() * (i + 1));
      [tracks[i], tracks[j]] = [tracks[j], tracks[i]];
    }
    playList(tracks, 0);
  }

  function openNow() {
    if (view.type !== 'now') go({type:'now'});
    else changed();
  }
  function now() {
    shownId = undefined;
    main.innerHTML = '<div class="stage"><div class="sleeve"></div><section class="info">' +
      '<div class="kicker" id="status"></div><h1 id="title"></h1><p id="artist"></p>' +
      '<div id="lyrics"></div></section></div><div class="timeline"><span id="elapsed"></span>' +
      '<div class="bar"><div></div></div><span id="duration"></span></div><div class="transport">' +
      button('queue', icon('queue') + t('queue')) +
      ['previous','rewind','toggle','forward','next'].map(k => button(k,
        k === 'rewind' ? '−10' : k === 'forward' ? '+10' : icon(k === 'toggle' ? 'play' : k),
        k === 'toggle' ? 'primary circle' : 'circle', t(k))).join('') +
      button('dim', icon('dim') + t('dim')) + '</div>';
    changed();
    focus('toggle');
  }
  function changed() {
    if (remote && (player.offline || player.status === 'stopped')) session = false;
    if ($('#connection')) $('#connection').textContent = player.offline ? t('offline') : '';
    if (!drawer.hidden && !remote) showQueue(false);
    if (!view || view.type !== 'now') return;
    const track = player.current;
    const playing = ['playing','buffering'].includes(player.status);
    const toggle = $('[data-do=toggle]');
    toggle.innerHTML = icon(playing ? 'paused' : 'play');
    toggle.setAttribute('aria-label', t(playing ? 'pause' : 'play'));
    $('#status').textContent = t(player.status);
    const id = track ? track.id : null;
    if (shownId !== id) {
      shownId = id;
      lyrics = [];
      lastLine = null;
      lyricPage = 0;
      $('#title').textContent = track ? track.title : t('stopped');
      $('#artist').textContent = track ? artist(track) : '';
      $('#lyrics').textContent = track ? t('loading') : '';
      $('.sleeve').innerHTML = track ? cover(track) : vinyl();
      const hue = String(track && (track.album || track.title) || 'M').split('')
        .reduce((n,c) => (n * 31 + c.charCodeAt(0)) % 360, 248);
      tv.style.setProperty('--tint', 'hsl(' + hue + ',38%,24%)');
      if (track) loadTrack(id, revision);
      if (!drawer.hidden && remote) showQueue(false);
    }
    tick();
  }
  async function loadTrack(id, rev) {
    const current = () => rev === revision && shownId === id;
    if (remote && api.rights.includes('media')) {
      api.track(id).then(x => { if (current()) $('.sleeve').innerHTML = cover(x); }).catch(() => {});
    }
    try {
      const data = await api.lyrics(id);
      if (!current()) return;
      lyrics = data.lines.filter(l => !l.background);
      if (!lyrics.length) {
        if (data.plain) {
          const plain = data.plain.split(/\r?\n/).filter(Boolean);
          view.plain = plain;
          plainLyrics();
        } else $('#lyrics').textContent = t(data.instrumental ? 'instrumental' : 'noLyrics');
      } else tick();
    } catch (_) { if (current()) $('#lyrics').textContent = t('noLyrics'); }
  }
  function plainLyrics() {
    const next = view.plain.length > 3 ? button('lyricPage', '↓', 'circle', t('next')) : '';
    $('#lyrics').innerHTML = '<div>' + view.plain.slice(lyricPage, lyricPage + 3).map(esc).join('<br>') + '</div>' + next;
  }
  function tick() {
    if (!view || view.type !== 'now' || document.hidden) return;
    const pos = player.position, duration = player.duration;
    const elapsed = $('#elapsed'), total = $('#duration');
    if (elapsed.textContent !== time(pos)) elapsed.textContent = time(pos);
    if (total.textContent !== time(duration)) total.textContent = time(duration);
    $('.bar div').style.transform = 'scaleX(' + (duration ? Math.min(1, pos / duration) : 0) + ')';
    if (!lyrics.length) return;
    const index = TVPlayer.lineAt(lyrics, pos);
    if (index === lastLine) return;
    lastLine = index;
    const line = i => lyrics[i] ? esc(lyrics[i].text) || '♪' : '';
    $('#lyrics').innerHTML = index < 0 ? '♪' :
      '<div>' + line(index - 1) + '</div><strong>' + line(index) + '</strong><div>' + line(index + 1) + '</div>';
  }

  let returnTo;
  function closeQueue() {
    ++queueRevision;
    drawer.hidden = true;
    drawer.innerHTML = '';
    queueRows = [];
    focus(returnTo);
  }
  async function showQueue(reset = true) {
    const serial = ++queueRevision;
    if (reset) {
      returnTo = document.activeElement.dataset.do;
      drawer.hidden = false;
      drawer.innerHTML = button('close', t('close'));
      focus('close');
    }
    const p = player;
    let current = p.index;
    try {
      if (remote) {
        const q = await api.queue();
        if (serial !== queueRevision || drawer.hidden || p !== player) return;
        current = q.current ? q.prev.length : -1;
        queueRows = q.prev.concat(q.current || [], q.next);
      } else queueRows = p.tracks;
      if (reset || queuePage >= queueRows.length) queuePage = Math.max(0, Math.floor(current / PAGE)) * PAGE;
      renderQueue(current);
    } catch (e) { if (serial === queueRevision) fail(e); }
  }
  let queueIndex;
  function renderQueue(current) {
    queueIndex = current;
    const active = document.activeElement.dataset.do;
    const slice = queueRows.slice(queuePage, queuePage + PAGE);
    drawer.innerHTML = '<div class="section"><h2>' + t('queue') + '</h2>' + button('close', '×', 'circle', t('close')) +
      '</div>' + slice.map((x, i) => row(remote ? x.track : x, i + queuePage, 'queue-', true, i + queuePage === current)).join('') +
      (!slice.length ? '<h2>' + t('empty') + '</h2>' : '') + pager(queuePage, queuePage + PAGE < queueRows.length);
    focus(active && active.startsWith('queue-') && drawer.querySelector('[data-do="' + active + '"]') ?
      active : slice.length ? 'queue-' + (current >= queuePage && current < queuePage + PAGE ? current : queuePage) : 'close');
  }

  function transport(cmd) {
    if (!player) return;
    if (remote && cmd === 'toggle' && player.status === 'playing') cmd = 'pause';
    if (remote && !session && !['pause','stop'].includes(cmd)) return fail({code:'startGuest'});
    if (!player.current && !remote) return toast(t('nothing_to_play'));
    player.control(cmd);
  }
  function act(cmd) {
    const [key, arg] = cmd.split('-');
    const i = Number(arg);
    if (!drawer.hidden) {
      if (cmd === 'close' || cmd === 'queue') return closeQueue();
      if (key === 'queue') {
        const item = queueRows[i];
        closeQueue();
        if (!remote) player.select(i);
        else if (session && api.rights.includes('queue')) {
          const current = player;
          api.playEntry(item.entry).then(s => current.receive(s)).catch(fail);
        } else hostPlay('track', item.track.id);
      } else if (cmd === 'nextPage' || cmd === 'prevPage') {
        queuePage += cmd === 'nextPage' ? PAGE : -PAGE;
        renderQueue(queueIndex);
      }
      return;
    }
    if (view.type === 'setup') {
      if (pending) return;
      readDraft();
      if (key === 'slot') return chooseSlot(arg);
      if (cmd === 'lang') {
        lang = lang === 'ru' ? 'en' : 'ru';
        save();
        view.focus = 'lang';
      } else if (cmd === 'tv' || cmd === 'remote') {
        draft.remote = cmd === 'remote';
        view.focus = cmd;
      } else if (cmd === 'connect') return connect();
      else if (cmd === 'forget') {
        delete prefs[slot];
        save();
        if (player && prefs.slot === slot) {
          player.close();
          player = api = null;
          history = [];
          seed = playlists = [];
        }
        view.focus = 'host';
        return chooseSlot(slot);
      } else return;
      return render();
    }

    if (key === 'kind') {
      view.kind = arg;
      view.manual = true;
      view.offset = 0;
      view.focus = cmd;
      return render();
    }
    switch (cmd) {
      case 'retry': render(); break;
      case 'home': home(); break;
      case 'library': browse('playlist'); break;
      case 'search': search(); break;
      case 'setup': draft = null; go({type:'setup'}); break;
      case 'now': openNow(); break;
      case 'queue': showQueue(); break;
      case 'dim': tv.classList.add('dim'); break;
      case 'mix': mix(); break;
      case 'part': hostPlay('part', String(view.part || 0)); break;
      case 'cycle': view.part = ((view.part || 0) + 1) % 4; view.focus = cmd; render(); break;
      case 'browse': picks.length ? browse(view.kind) : search(view.kind); break;
      case 'filter': search(view.kind, view.query); break;
      case 'all': hostPlay(view.kind, view.detail.id); break;
      case 'prevPage': stepPage(-1); break;
      case 'nextPage': stepPage(1); break;
      case 'lyricPage':
        lyricPage = lyricPage + 3 >= view.plain.length ? 0 : lyricPage + 3;
        plainLyrics(); focus(cmd); break;
      case 'find':
        if (view.query.trim()) browse(view.kind, view.query.trim());
        else toast(t('query'));
        break;
      case 'layout': searchLang = searchLang === 'ru' ? 'en' : 'ru'; view.focus = cmd; render(); break;
      case 'clear': view.query = ''; showQuery(); break;
      case 'delete': view.query = view.query.slice(0, -1); showQuery(); break;
      case 'space': view.query = (view.query + ' ').slice(0, 60); showQuery(); break;
      default:
        if (key === 'key') { view.query = (view.query + cmd.slice(4)).slice(0, 60); showQuery(); }
        else if (key === 'pick') openItem(picks[i], view.kind);
        else if (key === 'row') {
          if (view.detail || view.kind === 'track') startRows(i);
          else openItem(rows[i], view.kind);
        } else transport(cmd);
    }
  }

  function edit(el) {
    el.blur();
    el.readOnly = false;
    el.focus();
    el.click();
  }
  document.addEventListener('focusin', e => {
    const cmd = e.target.dataset.do || '';
    if (cmd.startsWith('row-')) {
      clearTimeout(previewTimer);
      const i = Number(cmd.slice(4));
      if (!$('.preview').firstChild) preview(i);
      else previewTimer = setTimeout(() => {
        if (document.activeElement === e.target) preview(i);
      }, 120);
    }
  });
  document.addEventListener('focusout', e => {
    if (e.target.tagName === 'INPUT') e.target.readOnly = true;
  });
  document.addEventListener('input', e => {
    if (pending) {
      ++attempt;
      pending = false;
      $('[data-do=connect]').textContent = t('test');
    }
    if (e.target.dataset.do === 'host' && prefs[slot] && draft.host === prefs[slot].host &&
        $('[data-do=token]').value === prefs[slot].token) {
      $('[data-do=token]').value = '';
      toast(t('again'));
    }
  });
  document.addEventListener('click', e => {
    wake();
    const el = e.target.closest('[data-do]');
    if (!el || !scope().contains(el)) return;
    if (el.tagName === 'INPUT') el.readOnly = false;
    else act(el.dataset.do);
  });
  document.addEventListener('keydown', e => {
    const cmd = TVNav.action(e);
    const el = document.activeElement;
    const dim = tv.classList.contains('dim');
    wake();
    if (el.tagName === 'INPUT' && !el.readOnly) {
      if (cmd === 'ok' || e.keyCode === 461 || e.keyCode === 27 || cmd === 'up' || cmd === 'down') {
        e.preventDefault();
        el.readOnly = true;
        readDraft();
        if (cmd === 'ok' || cmd === 'down') focus(el.dataset.do === 'host' ? 'token' : 'connect');
        else if (cmd === 'up') TVNav.move(tv, cmd);
      }
      return;
    }
    if (!cmd) return;
    e.preventDefault();
    if (dim && ['ok','back','left','right','up','down'].includes(cmd)) return;
    if (['left','right','up','down'].includes(cmd)) {
      const row = (el.dataset.do || '').startsWith('row-');
      if (row && cmd === 'down' && el.dataset.do === 'row-' + (rows.length - 1) && page.more)
        return stepPage(1);
      if (row && cmd === 'up' && el.dataset.do === 'row-0' && view.offset) return stepPage(-1);
      return TVNav.move(scope(), cmd);
    }
    if (e.repeat && !['forward','rewind'].includes(cmd)) return;
    if (cmd === 'ok') {
      if (el.tagName === 'INPUT') edit(el);
      else if (scope().contains(el)) el.click();
    } else if (cmd === 'back') back();
    else if (view.type !== 'setup') {
      const shortcut = {red:'home', green:'search', yellow:'queue', blue:'setup'};
      if (shortcut[cmd]) act(shortcut[cmd]);
      else if (cmd === 'pageDown' || cmd === 'pageUp') stepPage(cmd === 'pageDown' ? 1 : -1);
      else transport(cmd);
    }
  });
  window.addEventListener('resize', resize);
  window.addEventListener('pagehide', () => { if (player) player.close(); });
  document.addEventListener('visibilitychange', () => {
    if (document.hidden && player && !remote && player.audio) player.control('pause');
    if (!document.hidden) wake();
  });
  resize();
  setInterval(tick, 200);
  go({type:'setup'}, true);
})();

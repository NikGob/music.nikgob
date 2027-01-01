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
    mute: 'M3 9H7L13 4V20L7 15H3ZM17 9L23 15M23 9L17 15',
    repeat: 'M3 11V9Q3 6 6 6H21L17 2M21 13V15Q21 18 18 18H3L7 22',
    stop: 'M5 5H19V19H5Z',
    qr: 'M3 3H10V10H3ZM14 3H21V10H14ZM3 14H10V21H3ZM14 14H17V17H14ZM18 18H21V21H18ZM14 20H16M20 14V16',
    refresh: 'M20 12A8 8 0 1 1 17.6 6.3M20 4V9H15'
  };
  const icon = key => '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="' + paths[key] + '"/></svg>';
  const button = (cmd, label, cls = '', title = '') => '<button data-do="' + esc(cmd) + '" class="' + cls +
    '"' + (title ? ' aria-label="' + esc(title) + '"' : '') + '>' + label + '</button>';
  const time = ms => Math.floor(ms / 60000) + ':' + String(Math.floor(ms / 1000) % 60).padStart(2, '0');
  const PAGE = 6, BATCH = 48;
  const kinds = ['album','playlist','artist','track'];
  const activeDo = () => (document.activeElement && document.activeElement.dataset && document.activeElement.dataset.do) || '';
  let prefs = {};
  try { prefs = JSON.parse(localStorage.getItem('tv1')) || {}; } catch (_) {}
  let lang = prefs.lang === 'en' ? 'en' : 'ru', slot = prefs.slot || 'pc';
  let api, player, remote = false, localDaemon = false, session = false, view, history = [], draft, searchLang;
  let revision = 0, connecting, pairState = null, timer, idle, queuePage, queueRevision = 0, queueRows;
  let lyrics = [], lastLine, lastWord, shownId, lastAutoNowId = null, lyricPage = 0, previewTimer;
  let picks = [], page, rows = [], pending = false, manualSetup = false, failingOver = null;

  function migrateLegacyPool() {
    if (prefs.pool && prefs.pool.token && Array.isArray(prefs.pool.hosts) && prefs.pool.hosts.length) return;
    const order = ['pi', 'pc', 'phone'];
    const entries = order
      .map(k => prefs[k] && prefs[k].host && prefs[k].token ? { slot: k, host: prefs[k].host.trim(), token: prefs[k].token.trim(), label: prefs[k].label || '' } : null)
      .filter(Boolean);
    if (!entries.length) return;
    const primary = entries.find(e => e.slot === slot) || entries[0];
    const sameToken = entries.filter(e => e.token === primary.token);
    prefs.pool = {
      token: primary.token,
      hosts: TVApi.mergeHostList(sameToken.map(e => ({ host: e.host, label: e.label, slot: e.slot }))),
      active: primary.host
    };
  }
  migrateLegacyPool();

  function hostDisplayLabel(entry) {
    if (!entry) return '';
    if (entry.label && entry.label.trim()) return entry.label.trim();
    return t(entry.slot || 'pc') || entry.host.replace(/^https?:\/\//i, '');
  }

  function orderedPoolHosts(preferHost) {
    if (!prefs.pool || !Array.isArray(prefs.pool.hosts)) return [];
    const list = prefs.pool.hosts.slice();
    const target = preferHost || prefs.pool.active;
    if (target) {
      list.sort((a, b) => (a.host === target ? -1 : b.host === target ? 1 : 0));
    }
    return list;
  }

  async function failoverHost(failedHosts = new Set(), current = () => true) {
    const pool = prefs.pool, from = api;
    if (!from || !pool || !pool.token || !Array.isArray(pool.hosts)) return false;
    const others = pool.hosts.filter(h => h.host !== from.base && !failedHosts.has(h.host));
    if (!others.length) return false;
    // Share the connection probe, but check each caller before switching or saving a host.
    if (!failingOver || failingOver.from !== from) {
      failingOver = { from, request: TVApi.connectPool(others, pool.token, fetch, undefined, 3000) };
    }
    const attempt = failingOver;
    try {
      const res = await attempt.request;
      if (!current() || prefs.pool !== pool || failedHosts.has(res.client.base)) return false;
      if (api !== from) return api === res.client;
      api = res.client;
      if (player) player.api = api;
      pool.hosts = TVApi.mergeHostList(res.hosts, pool.hosts);
      pool.active = res.active.host;
      save();
      toast(t('switchedTo') + ' ' + hostDisplayLabel(res.active));
      return true;
    } catch (_) {
      return false;
    } finally {
      if (failingOver === attempt) failingOver = null;
    }
  }
  const t = key => translate(key, lang);
  const name = item => item.title || item.name;
  const artist = item => (item.artists || []).join(', ');
  const scope = () => drawer.hidden ? tv : drawer;
  function focus(cmd) {
    const nodes = Array.from(scope().querySelectorAll('[data-do]:enabled')).filter(el => el.offsetWidth);
    const target = nodes.find(el => el.dataset.do === cmd) || nodes[0];
    if (target) target.focus({ preventScroll: true });
  }
  function toast(msg, ms = 4200) {
    clearTimeout(timer);
    const node = $('#toast');
    if (!node) return;
    node.textContent = msg;
    node.hidden = false;
    timer = setTimeout(() => { node.hidden = true; }, ms);
  }
  const fail = (e, host = '') => {
    const base = t(e.code) || t('error') + ' ' + (e.status || '');
    const cleanHost = String(host || '').replace(/^https?:\/\//i, '').replace(/\/+$/, '');
    toast(cleanHost ? base + ' (' + cleanHost + ')' : base, cleanHost ? 9000 : 4200);
  };
  function save() {
    prefs.lang = lang;
    try { localStorage.setItem('tv1', JSON.stringify(prefs)); } catch (_) { toast(t('storage')); }
  }
  function resize() {
    tv.style.transform = 'scale(' + Math.min(innerWidth / 1920, innerHeight / 1080) + ')';
  }
  let manualDim = false;
  function wake() {
    manualDim = false;
    clearTimeout(idle);
    tv.classList.remove('dim');
    if (view && view.type === 'now' && !view.full) idle = setTimeout(() => tv.classList.add('dim'), 180000);
  }
  function vinyl() {
    return '<div class="art"><div class="orbit"></div><div class="record"><div class="label">' +
      '<img src="assets/mark.svg" alt=""></div></div><i>✦</i><i>✦</i><i>✦</i></div>';
  }
  function cover(item, cls = '') {
    const urls = api.coverUrls ? api.coverUrls(item) : (api.cover(item) ? [api.cover(item)] : []);
    const src = urls[0] || '';
    const fallbacks = urls.slice(1).join('|');
    const hue = String(item.id || name(item)).split('').reduce((n,c) => n + c.charCodeAt(0), 0) % 5;
    return '<span class="cover tone' + hue + ' ' + cls + '">' + icon('note') +
      (src ? '<img decoding="async" alt="" src="' + esc(src) + '"' +
        (fallbacks ? ' data-fallbacks="' + esc(fallbacks) + '"' : '') + '>' : '') + '</span>';
  }
  document.addEventListener('error', e => {
    if (!e.target || !e.target.matches || !e.target.matches('.cover img')) return;
    const rest = (e.target.dataset.fallbacks || '').split('|').filter(Boolean);
    if (rest.length) {
      e.target.dataset.fallbacks = rest.slice(1).join('|');
      e.target.src = rest[0];
    } else {
      e.target.remove();
    }
  }, true);

  function hasSavedHost() {
    if (prefs.pool && prefs.pool.token && Array.isArray(prefs.pool.hosts) && prefs.pool.hosts.length) return true;
    return ['pc', 'pi', 'phone'].some(k => prefs[k] && prefs[k].host && prefs[k].token &&
      prefs[k].host.trim() && prefs[k].token.trim());
  }
  function stopPairing() {
    if (!pairState) return;
    clearTimeout(pairState.pollTimer);
    clearInterval(pairState.tickTimer);
    if (pairState.controller) pairState.controller.abort();
    pairState = null;
  }

  function chrome() {
    document.documentElement.lang = lang;
    const setup = view.type === 'setup';
    const pair = view.type === 'pair';
    const preAuth = setup || pair;
    const brand = '<div class="brand"><img src="assets/mark.svg" alt="">music<span>.nikgob</span></div>';
    const badge = '<span class="guest">' + icon('guest') + t('guest') + '</span>';
    $('header').innerHTML = brand + (preAuth ? badge + button('lang', icon('lang') +
      (lang === 'ru' ? 'Русский' : 'English'), 'language') :
      '<nav>' + ['home', 'library', 'search', 'now'].map(key => button(key,
        (key === 'search' ? icon('search') : '') + t(key), view.type === key ? 'selected' : '')).join('') +
      '</nav>' + badge + button('setup', icon('settings'), 'circle', t('settings')));
    $('footer').innerHTML = preAuth ?
      '<span>← ↑ ↓ →</span> &nbsp; ' + t('choose') + '　 <span>OK</span> &nbsp; ' + t(pair ? 'pairPress' : 'edit') +
      '<b></b>↩ &nbsp;' + t('back') :
      ['home','search','queue','settings'].map((key,i) => '<span><i class="c' + i + '"></i>' + t(key) + '</span>').join('') +
      '<b></b><span id="connection">' + (player && player.offline ? t('offline') : '') +
      '</span>' + icon(remote && !localDaemon ? 'remote' : 'tv') + t(remote && !localDaemon ? 'remote' : 'tv');
  }

  function go(next, replace = false) {
    if (view && !replace) {
      view.focus = activeDo();
      history.push(view);
      if (history.length > 10) history.shift();
    }
    view = next;
    render();
  }

  function back() {
    if (!drawer.hidden) return closeQueue();
    if (view.type === 'setup' && connecting) return cancelConnect();
    if (view.type === 'now' && view.full) return toggleLyrics();
    if (history.length) return go(history.pop(), true);
    if (player && view.type !== 'home') return home();
    if (window.webOS && webOS.platformBack) webOS.platformBack();
    else if (window.PalmSystem) window.close();
  }

  function render() {
    ++revision;
    stopPairing();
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
      case 'pair': renderPair(); break;
      case 'setup': setup(); break;
      case 'home': renderHome(); break;
      case 'search': keyboard(); break;
      case 'library': library(); break;
      case 'now': now(); break;
    }
  }

  function updatePairCountdown() {
    if (!pairState || !pairState.expiresAt || pairState.connecting) return;
    const leftMs = Math.max(0, pairState.expiresAt - Date.now());
    const statusText = $('#pairStatusText');
    if (statusText) statusText.textContent = t('pairWaiting') + ' · ' + time(leftMs);
    if (leftMs === 0) {
      const rev = pairState.rev;
      startPairSession(rev);
    }
  }

  function renderPair() {
    const group = '<span class="pair-group" aria-hidden="true">' +
      '<span class="pair-digit">·</span>'.repeat(3) + '</span>';
    const keyboardIcon = '<svg viewBox="0 0 24 24" aria-hidden="true">' +
      '<rect x="2" y="5" width="20" height="14" rx="3"/>' +
      '<path d="M6 9h.1M10 9h.1M14 9h.1M18 9h.1M6 12h.1M10 12h.1M14 12h.1M18 12h.1M9 15h6"/></svg>';
    main.innerHTML = '<section class="pair-panel"><div class="qr-card" id="pairQr"></div>' +
      '<div class="pair-info-col"><h1 id="pairTitle"></h1>' +
      '<ol class="pair-steps"><li><b>1</b><span id="pairScan"></span></li>' +
      '<li><b>2</b><span id="pairConfirm"></span></li></ol>' +
      '<div class="pair-code" id="pairCode" role="img">' + group + ' ' + group + '</div>' +
      '<div class="pair-status" id="pairStatus"><i class="pulse-dot"></i><span id="pairStatusText"></span></div>' +
      '<div class="pair-actions">' +
      button('pairRefresh', icon('refresh') + '<span></span>', 'primary') +
      button('pairManual', keyboardIcon + '<span></span>') + '</div></div></section>';
    refreshPairLabels(true);
    startPairSession(revision);
  }

  function refreshPairLabels(initial = false) {
    if (!initial) chrome();
    $('#pairTitle').textContent = t('pairTitle');
    $('#pairScan').textContent = t('pairScan');
    $('#pairConfirm').textContent = t('pairConfirm');
    $('[data-do=pairRefresh] span').textContent = t('pairNewCode');
    $('[data-do=pairManual] span').textContent = t('pairManual');
    if (pairState && pairState.connecting) $('#pairStatusText').textContent = t('pairConnecting');
    else if (pairState && pairState.expiresAt) updatePairCountdown();
    else $('#pairStatusText').textContent = t($('#pairStatus').classList.contains('offline') ? 'pairOffline' : 'pairRefreshing');
    focus(initial ? view.focus || 'pairRefresh' : 'lang');
  }

  async function startPairSession(rev) {
    stopPairing();
    if (rev !== revision || !view || view.type !== 'pair') return;
    const ctrl = new AbortController();
    const st = { rev, controller: ctrl, pollTimer: null, tickTimer: null, expiresAt: 0, connecting: false };
    pairState = st;
    const statusBox = $('#pairStatus');
    const statusText = $('#pairStatusText');
    const qrBox = $('#pairQr');
    const codeEl = $('#pairCode');
    const digits = codeEl.querySelectorAll('.pair-digit');
    // Retire both representations of the old session before awaiting a new one.
    codeEl.setAttribute('aria-hidden', 'true');
    codeEl.removeAttribute('aria-label');
    digits.forEach(el => { el.textContent = '·'; });
    qrBox.innerHTML = '<div class="qr-loading"></div>';
    statusBox.classList.remove('offline');
    statusText.textContent = t('pairRefreshing');
    try {
      const data = await TVApi.startPairing('LG webOS TV', fetch, ctrl);
      if (pairState !== st || rev !== revision) return;
      qrBox.innerHTML = TVQr.renderSvg(TVApi.pairUrl(data.code));
      digits.forEach((el, i) => { el.textContent = data.code[i]; });
      codeEl.setAttribute('aria-label', TVApi.formatCode(data.code));
      codeEl.removeAttribute('aria-hidden');
      st.code = data.code;
      st.pairId = data.pair_id;
      st.pollSecret = data.poll_secret;
      st.expiresAt = Date.now() + data.expires_in * 1000;
      updatePairCountdown();
      st.tickTimer = setInterval(updatePairCountdown, 1000);
      st.pollTimer = setTimeout(() => pollPairOnce(st), 2000);
    } catch (_) {
      if (pairState !== st || rev !== revision) return;
      qrBox.innerHTML = icon('qr');
      statusBox.classList.add('offline');
      statusText.textContent = t('pairOffline');
    }
  }

  async function pollPairOnce(st) {
    if (pairState !== st || st.rev !== revision || st.connecting) return;
    if (st.expiresAt && Date.now() >= st.expiresAt) return startPairSession(st.rev);
    const ctrl = new AbortController();
    st.controller = ctrl;
    try {
      const res = await TVApi.pollPairing(st.pairId, st.pollSecret, fetch, ctrl);
      if (pairState !== st || st.rev !== revision) return;
      if (res.status === 'expired') return startPairSession(st.rev);
      if (res.status === 'approved') return completePairing(st, res);
      if (Number.isFinite(res.expires_in) && res.expires_in > 0) {
        st.expiresAt = Math.min(st.expiresAt, Date.now() + res.expires_in * 1000);
      }
      st.pollTimer = setTimeout(() => pollPairOnce(st), 2000);
    } catch (_) {
      if (pairState !== st || st.rev !== revision) return;
      st.pollTimer = setTimeout(() => pollPairOnce(st), 3000);
    }
  }

  function activateConnection(linked, token, fallbackSlot) {
    if (player) player.close();
    api = linked.client;
    localDaemon = Boolean(linked.localDaemon);
    remote = localDaemon;
    slot = localDaemon ? 'tv' : (linked.active.slot || fallbackSlot || slot);
    const savedHosts = linked.hosts && linked.hosts.length ? linked.hosts : (prefs.pool && prefs.pool.hosts || []);
    const activeHost = localDaemon ? (savedHosts[0] && savedHosts[0].host || linked.active.host) : linked.active.host;
    prefs.pool = { token, hosts: savedHosts, active: activeHost };
    if (!localDaemon) {
      prefs[slot] = { host: linked.active.host, token, remote: false, label: linked.active.label || '' };
      prefs.slot = slot;
    }
    save();
    draft = null;
    manualSetup = false;
    session = localDaemon;
    lastAutoNowId = null;
    player = new TVPlayer.Player(api, remote, changed, fail, undefined, localDaemon ? null : failoverHost);
    if (localDaemon) {
      player.follow(linked.state);
      if (linked.state && linked.state.track && linked.state.status !== 'stopped') {
        lastAutoNowId = linked.state.track.id;
        history = [];
        go({ type: 'now' }, true);
        return;
      }
    }
    home();
  }

  async function completePairing(st, res) {
    st.connecting = true;
    clearTimeout(st.pollTimer);
    clearInterval(st.tickTimer);
    const statusText = $('#pairStatusText');
    if (statusText) statusText.textContent = t('pairConnecting');
    const attempt = new AbortController();
    st.controller = attempt;
    const targetSlot = ['pc', 'pi', 'phone'].includes(res.slot) ? res.slot : 'pc';
    const candidates = TVApi.mergeHostList(res.hosts, [{ host: res.host, label: res.label || '', slot: targetSlot }]);
    try {
      let linked = null;
      try {
        linked = await TVApi.connectLocalDaemon(candidates, res.token, fetch, attempt, 1500);
      } catch (_) {}
      if (!linked) {
        linked = await TVApi.connectPool(candidates, res.token, fetch, attempt, 4000);
      }
      if (pairState !== st || st.rev !== revision) return;
      stopPairing();
      activateConnection(linked, res.token, targetSlot);
    } catch (e) {
      if (pairState !== st || st.rev !== revision) return;
      draft = { host: e.host || res.host || '', token: res.token || '', remote: false };
      slot = targetSlot;
      fail(e, e.host || res.host);
      startPairSession(st.rev);
    }
  }

  function chooseSlot(key) {
    slot = key;
    view.focus = prefs[key] ? 'connect' : 'host';
    draft = Object.assign({ host: '', token: '', remote: false }, prefs[key]);
    render();
  }
  function setup() {
    if (!draft) {
      const activeEntry = prefs.pool && prefs.pool.hosts.find(h => h.host === prefs.pool.active);
      draft = activeEntry
        ? { host: activeEntry.host, token: prefs.pool.token, remote: false }
        : Object.assign({ host: '', token: '', remote: false }, prefs[slot]);
    }
    const hasPool = Boolean(prefs.pool && prefs.pool.token && prefs.pool.hosts && prefs.pool.hosts.length);
    if (hasPool && !manualSetup) {
      const hosts = prefs.pool.hosts;
      const rowsHtml = hosts.map((h, i) => {
        const isCurrent = api ? api.base === h.host : prefs.pool.active === h.host;
        const subtitle = (isCurrent ? t('activeHost') + ' · ' : '') + h.host.replace(/^https?:\/\//i, '');
        return button('hostpick-' + i, icon(h.slot || 'pc') + '<strong>' + esc(hostDisplayLabel(h)) +
          '</strong><small>' + esc(subtitle) + '</small>', 'row' + (isCurrent ? ' active' : ''));
      }).join('');
      main.innerHTML = '<section class="poster">' + vinyl() + '<p>' + t('netAuto') + '</p></section>' +
        '<section class="form"><h1>' + t('netHosts') + '</h1>' +
        '<div class="list">' + rowsHtml + '</div>' +
        '<div class="actions">' +
        button('pair', icon('qr') + t('pairByCode'), 'primary') +
        button('manualMode', t('manualEntry')) +
        button('forget', t('disconnectTv')) + '</div></section>';
      focus(view.focus || 'hostpick-0');
      return;
    }
    const field = (key, symbol, hint) => '<label>' + t(key) + '<span>' + icon(symbol) +
      '<input readonly autocomplete="off" spellcheck="false" data-do="' + key + '" type="' +
      (key === 'token' ? 'password' : 'text') + '" placeholder="' + hint + '" maxlength="128"></span></label>';
    main.innerHTML = '<section class="poster">' + vinyl() + '<p>' + t('privacy') + '</p></section>' +
      '<section class="form"><h1>' + t('connect') + '</h1><p>' + t('intro') + '</p>' +
      button('pair', icon('qr') + t('pairByCode'), 'pair-entry') +
      field('host', 'tv', '192.168.0.157:47210') +
      field('token', 'lock', 'nk_…') +
      '<div class="actions">' + button('connect', t('test') + icon('right'), 'primary') +
      (hasPool ? button('poolMode', t('back')) : '') + '</div></section>';
    $('[data-do=host]').value = draft.host;
    $('[data-do=token]').value = draft.token;
    focus(view.focus || (draft.host && draft.token ? 'connect' : 'host'));
  }

  function readDraft() {
    const h = $('[data-do=host]'), tk = $('[data-do=token]');
    if (h) draft.host = h.value.trim();
    if (tk) draft.token = tk.value.trim();
  }

  function cancelConnect() {
    if (connecting) connecting.abort();
    connecting = null;
    const btn = $('[data-do=connect]');
    if (btn) btn.textContent = t('test');
    const h1 = $('.form h1');
    if (h1) h1.textContent = manualSetup ? t('connect') : t('netHosts');
  }

  async function connectPoolList(hosts, token, tryLocal = true) {
    if (connecting) return;
    const attempt = new AbortController();
    connecting = attempt;
    const h1 = $('.form h1');
    if (h1) h1.textContent = t('checking');
    const btn = $('[data-do=connect]');
    if (btn) btn.textContent = t('cancel');
    try {
      let linked = null;
      if (tryLocal) {
        try {
          linked = await TVApi.connectLocalDaemon(hosts, token, fetch, attempt, 1500);
        } catch (_) {}
      }
      if (!linked) {
        linked = await TVApi.connectPool(hosts, token, fetch, attempt, 4000);
      }
      if (connecting !== attempt) return;
      connecting = null;
      activateConnection(linked, token, slot);
    } catch (e) {
      if (connecting !== attempt) return;
      cancelConnect();
      fail(e, e.host || (hosts[0] && hosts[0].host));
    }
  }

  async function connect() {
    readDraft();
    return connectPoolList([{ host: draft.host, label: '', slot }], draft.token);
  }

  function home() {
    history = [];
    go({ type: 'home', kind: 'album', offset: 0 }, true);
  }
  function tabs(kinds) {
    return '<div class="tabs">' + kinds.map(k =>
      button('kind-' + k, t(k), k === view.kind ? 'selected' : '')).join('') + '</div>';
  }
  function loadingError(e) {
    if ((e.code === 'network' || e.code === 'timeout') && prefs.pool && prefs.pool.hosts && prefs.pool.hosts.length > 1) {
      const id = revision;
      failoverHost(new Set(), () => id === revision).then(switched => {
        if (switched && id === revision) render();
      });
    }
    main.innerHTML = '<div class="center"><h2>' + esc(t(e.code) || t('error')) + '</h2>' +
      button('retry', t('retry'), 'primary') + '</div>';
    focus('retry');
  }
  async function renderHome() {
    const id = revision;
    main.innerHTML = '<section class="hero">' + vinyl() + '<div class="kicker">' + icon('shuffle') +
      t('catalog') + '</div><h1>' + t('mix') + '</h1>' +
      button('mix', icon('play') + t('mixPlay'), 'primary') +
      '</section><div class="section"><h2>' + t('pick') + '</h2>' + tabs(kinds) +
      button('browse', icon('right'), 'circle', t('library')) + '</div><div class="cards">' + t('loading') + '</div>';
    focus(view.focus || 'mix');
    try {
      const result = await api.browse(view.kind, 0, 5, !remote);
      if (id !== revision) return;
      picks = result.items;
      $('.cards').innerHTML = picks.map((x,i) => button('pick-' + i, cover(x) +
        '<strong>' + esc(name(x)) + '</strong><small>' + esc(artist(x)) + '</small>', 'card')).join('') ||
        '<p>' + t('empty') + '</p>';
      if (view.focus && view.focus.startsWith('pick-') && activeDo() === 'home') focus(view.focus);
    } catch (e) { if (id === revision) loadingError(e); }
  }
  function browse(kind, query = '', detail = null) {
    go({type:'library', kind, query, detail, offset:0});
  }
  function openItem(item, kind) {
    if (kind === 'track') return playList(picks, picks.indexOf(item));
    browse(kind, '', item);
  }
  function pager(offset, more, total) {
    return '<div class="pager">' + (offset ? button('prevPage', icon('left'), 'circle', t('previous')) : '') +
      '<span>' + t('page') + ' ' + (1 + offset / PAGE) + (total ? ' / ' + Math.ceil(total / PAGE) : '') + '</span>' +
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
    return api.browse(v.kind, offset, limit, !remote);
  }

  async function library() {
    const id = revision;
    const { detail, kind, query, offset } = view;
    rows = [];
    page = null;
    main.innerHTML = '<div class="section"><h2>' + esc(detail ? name(detail) : query || t('library')) +
      '</h2>' + (detail ? '' : tabs(kinds)) +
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
        pager(offset, page.more, page.total) + '</section>';
      let target = view.focus || (rows.length ? 'row-0' : 'filter');
      if (target.startsWith('row-') && !rows[Number(target.slice(4))]) target = rows.length ? 'row-0' : 'filter';
      if (!target.startsWith('row-') || activeDo() !== 'filter') preview(0);
      if (activeDo() === 'filter') focus(target);
    } catch (e) { if (id === revision) loadingError(e); }
  }

  function preview(i) {
    const item = view.detail || rows[i];
    if (!item || !$('.preview')) return;
    $('.preview').innerHTML = cover(item, 'big') + '<h2>' + esc(name(item)) + '</h2><p>' + esc(artist(item)) + '</p>' +
      (view.detail ? '<div class="actions">' + button('all', icon('play') + t('play'), 'primary') +
        button('shuffleAll', icon('shuffle') + t('shuffle')) + '</div>' : '');
  }

  function stepPage(step) {
    if (view.type !== 'library' || !page || (step > 0 ? !page.more : !view.offset)) return;
    view.offset += step * PAGE;
    view.focus = step > 0 ? 'row-0' : 'row-' + (PAGE - 1);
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

  function continuation(v, offset) {
    return consumed => fetchPage(v, offset + consumed, BATCH);
  }
  function startRows(i) {
    if (!page) return;
    const more = page.more ? continuation(Object.assign({}, view), view.offset + rows.length) : null;
    playList(rows, i, more);
  }

  function itemAt(items, i) {
    if (Array.isArray(items) && Number.isInteger(i) && i >= 0 && i < items.length) return items[i];
  }

  function hasTrackId(track) {
    return track && track.id != null && track.id !== '';
  }

  function playList(items, i, more, shuffle = false) {
    const track = itemAt(items, i);
    if (remote) {
      if (!hasTrackId(track)) return fail({code:'noFile'});
      return hostPlay('track', track.id, shuffle);
    }
    if (!track || !track.local) return fail({code:'noFile'});
    session = true;
    player.start(items, i, more, shuffle);
    openNow();
  }
  async function hostPlay(kind, id, shuffle = false) {
    const p = player;
    const rev = revision;
    const ok = await p.send('play', {kind, id, shuffle});
    if (ok && p === player) {
      session = true;
      if (rev === revision) openNow();
    }
  }

  async function playCollection(shuffle) {
    if (remote) return hostPlay(view.kind, view.detail.id, shuffle);
    if (pending) return;
    pending = true;
    const rev = revision;
    const v = Object.assign({}, view);
    let offset = 0;
    try {
      // A playlist may start with a whole page of tracks unavailable on TV.
      for (;;) {
        const batch = await fetchPage(v, offset, BATCH);
        if (rev !== revision) return;
        offset += batch.items.length;
        const tracks = batch.items.filter(x => x.local);
        if (tracks.length) return playList(tracks, 0, batch.more ? continuation(v, offset) : null, shuffle);
        if (!batch.more || !batch.items.length) return fail({code:'noFile'});
      }
    } catch (e) { if (rev === revision) fail(e); }
    finally { if (rev === revision) pending = false; }
  }

  async function mix() {
    if (pending) return;
    pending = true;
    const rev = revision;
    try {
      const result = await api.browse('track', 0, BATCH, !remote);
      if (rev !== revision) return;
      const tracks = result.items.filter(x => remote || x.local);
      if (!tracks.length) return toast(t('empty'));
      if (remote) return hostPlay('track', tracks[Math.floor(Math.random() * tracks.length)].id, true);
      playList(tracks, 0, null, true);
    } catch (e) { if (rev === revision) fail(e); }
    finally { if (rev === revision) pending = false; }
  }

  function openNow() {
    if (view.type !== 'now') go({type:'now'});
    else changed();
  }
  function now() {
    shownId = undefined;
    tv.classList.toggle('full', !!view.full);
    main.innerHTML = '<div class="stage"><div class="sleeve"></div><section class="info">' +
      '<div class="kicker" id="status"></div><h1 id="title"></h1><p id="artist"></p>' +
      '<div id="lyrics"></div></section></div><div class="extras"><p id="upNext"></p>' +
      button('fullscreen', t(view.full ? 'compact' : 'fullscreen')) +
      button('dim', icon('dim') + t('dim')) + '</div><div class="timeline"><span id="elapsed"></span>' +
      '<div class="bar"><div></div></div><span id="duration"></span></div><div class="transport">' +
      button('queue', icon('queue') + t('queue')) + button('shuffle', icon('shuffle'), 'circle', t('shuffle')) +
      button('repeat', icon('repeat') + '<span></span>', 'repeat', t('repeat')) +
      ['previous','rewind','toggle','forward','next'].map(k => button(k,
        k === 'rewind' ? '−10' : k === 'forward' ? '+10' : icon(k === 'toggle' ? 'play' : k),
        k === 'toggle' ? 'primary circle' : 'circle', t(k))).join('') +
      button('volDown', '−', 'circle', t('volDown')) + button('mute', '', 'volume', t('mute')) +
      button('volUp', '+', 'circle', t('volUp')) + '</div>';
    changed();
    focus('toggle');
  }

  function toggleLyrics() {
    const control = $('[data-do=fullscreen]');
    if (!control) return;
    view.full = !view.full;
    tv.classList.toggle('full', view.full);
    control.textContent = t(view.full ? 'compact' : 'fullscreen');
    wake();
    if (view.plain && view.plain.length) plainLyrics();
    lastLine = null;
    tick();
    focus('fullscreen');
  }
  function updateControls() {
    const next = player.next;
    $('#upNext').textContent = next ? t('upNext') + ': ' + name(next) + (artist(next) ? ' · ' + artist(next) : '') : '';
    const shuffle = $('[data-do=shuffle]'), repeat = $('[data-do=repeat]'), mute = $('[data-do=mute]');
    shuffle.classList.toggle('selected', player.shuffle);
    shuffle.setAttribute('aria-pressed', String(player.shuffle));
    repeat.classList.toggle('selected', player.repeat !== 'off');
    repeat.querySelector('span').textContent = t(player.repeat);
    repeat.setAttribute('aria-label', t('repeat') + ': ' + t(player.repeat));
    mute.classList.toggle('selected', player.muted);
    mute.setAttribute('aria-label', t(player.muted ? 'unmute' : 'mute'));
    mute.innerHTML = icon(player.muted ? 'mute' : 'remote') +
      (Number.isFinite(player.volume) ? Math.round(player.volume * 100) + '%' : '');
  }
  function changed() {
    if (remote && !localDaemon && (player.offline || player.status === 'stopped')) session = false;
    if ($('#connection')) $('#connection').textContent = player.offline ? t('offline') : '';
    if (!drawer.hidden && !remote) showQueue(false);
    if (localDaemon && player.current && ['playing', 'buffering'].includes(player.status) &&
        player.current.id !== lastAutoNowId && view && view.type === 'home') {
      lastAutoNowId = player.current.id;
      openNow();
      return;
    }
    if (!view || view.type !== 'now') return;
    updateControls();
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
      view.plain = null;
      if (activeDo().startsWith('lyric')) focus('fullscreen');
      $('#title').textContent = track ? track.title : t('stopped');
      $('#artist').textContent = track ? artist(track) : '';
      setLyricsText(track ? t('loading') : '');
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
    const peerClients = () => (localDaemon && api.coverBases || []).map(b => new TVApi.Api(b, api.token, fetch));
    if (remote && api.rights.includes('media')) {
      (async () => {
        let info = await api.track(id).catch(() => null);
        if (!info || !info.cover) {
          for (const peer of peerClients()) {
            const alt = await peer.track(id).catch(() => null);
            if (alt && alt.cover) { info = alt; break; }
          }
        }
        if (info && current()) $('.sleeve').innerHTML = cover(info);
      })();
    }
    try {
      let data = await api.lyrics(id).catch(() => null);
      if (!data && localDaemon) {
        for (const peer of peerClients()) {
          data = await peer.lyrics(id).catch(() => null);
          if (data) break;
        }
      }
      if (!data) throw new Error('noLyrics');
      if (!current()) return;
      const lines = (data.lines || []).filter(l => !l.background);
      lyrics = data.timing === 'none' ? [] : lines;
      if (!lyrics.length) {
        const plain = data.plain ? data.plain.split(/\r?\n/) : lines.map(l => l.text);
        view.plain = plain.filter(line => line && line.trim());
        if (view.plain.length) {
          plainLyrics();
        } else setLyricsText(t(data.instrumental ? 'instrumental' : 'noLyrics'));
      } else tick();
    } catch (_) { if (current()) setLyricsText(t('noLyrics')); }
  }
  function setLyricsText(text) {
    const area = $('#lyrics');
    if (area) area.textContent = text;
  }
  function plainLyrics() {
    const area = $('#lyrics');
    if (!area) return;
    area.innerHTML = '<div class="verses"><div></div></div><div class="lyricPager">' +
      button('lyricPrev', '↑', 'circle', t('previous')) + '<span></span>' +
      button('lyricNext', '↓', 'circle', t('next')) + '</div>';
    const text = $('.verses>div');
    if (!text) return;
    text.innerHTML = view.plain.map(line => '<div dir="auto">' + esc(line) + '</div>').join('');
    showLyricPage(lyricPage);
  }

  function showLyricPage(index) {
    // The viewport holds exactly five visual lines, even for one long paragraph.
    const verses = $('.verses');
    if (!verses || !verses.firstChild || verses.clientHeight <= 0) return;
    const label = $('.lyricPager span');
    const prev = $('[data-do=lyricPrev]'), next = $('[data-do=lyricNext]');
    if (!label || !prev || !next) return;
    const text = verses.firstChild;
    const pages = Math.ceil(text.offsetHeight / verses.clientHeight);
    lyricPage = Math.max(0, Math.min(index, pages - 1));
    text.style.transform = 'translateY(-' + lyricPage * verses.clientHeight + 'px)';
    label.textContent = (lyricPage + 1) + ' / ' + pages;
    const active = activeDo();
    prev.disabled = !lyricPage;
    next.disabled = lyricPage === pages - 1;
    if (active === 'lyricPrev' && prev.disabled) focus('lyricNext');
    if (active === 'lyricNext' && next.disabled) focus('lyricPrev');
  }

  function karaoke(line) {
    if (!line.words || !line.words.length) return esc(line.text) || '♪';
    // Preserve punctuation and spacing when the source provides separate syllables.
    let cursor = 0, html = '';
    for (const word of line.words) {
      const start = line.text.indexOf(word.text, cursor);
      if (start < 0) return line.words.map(w => '<span>' + esc(w.text) + '</span>').join(' ');
      html += esc(line.text.slice(cursor, start)) + '<span>' + esc(word.text) + '</span>';
      cursor = start + word.text.length;
    }
    return html + esc(line.text.slice(cursor));
  }

  function syncedLyrics(index, pos) {
    const area = $('#lyrics');
    if (!area) return;
    const current = lyrics[index];
    const anchor = index < 0 ? TVPlayer.lineAt(lyrics, pos, true) : index;
    const key = index < 0 ? 'gap-' + anchor : index;
    if (key !== lastLine) {
      lastLine = key;
      lastWord = null;
      if (player.status === 'playing' && !manualDim) wake();
      const start = Math.max(0, Math.min(anchor - 2, lyrics.length - 5));
      area.innerHTML = lyrics.slice(start, start + 5).map((line, i) => {
        const distance = Math.abs(start + i - index);
        const cls = !distance ? 'current' : distance === 1 ? 'near' : 'far';
        return '<div dir="auto" class="' + cls + '">' +
          (distance ? esc(line.text) || '♪' : karaoke(line)) + '</div>';
      }).join('');
      // Let the active line wrap, dropping distant context first when needed.
      let first = start, last = start + area.children.length - 1;
      while (area.scrollHeight > area.clientHeight && first < last) {
        if (anchor - first > last - anchor) {
          area.firstChild.remove();
          first++;
        } else {
          area.lastChild.remove();
          last--;
        }
      }
      if (area.firstChild && area.scrollHeight > area.clientHeight) area.firstChild.classList.add('long');
    }
    if (!current || !current.words || !current.words.length) return;
    const word = TVPlayer.wordAt(current.words, pos);
    const keyWord = word < 0 ? 'gap-' + TVPlayer.wordAt(current.words, pos, true) : word;
    if (keyWord === lastWord) return;
    lastWord = keyWord;
    area.querySelectorAll('.current span').forEach((span, i) => {
      span.className = i === word ? 'singing' : current.words[i].start_ms <= pos ? 'sung' : '';
    });
  }
  function tick() {
    if (!view || view.type !== 'now' || document.hidden) return;
    const pos = player.position, duration = player.duration;
    const elapsed = $('#elapsed'), total = $('#duration'), bar = $('.bar div');
    if (!elapsed || !total || !bar) return;
    if (elapsed.textContent !== time(pos)) elapsed.textContent = time(pos);
    if (total.textContent !== time(duration)) total.textContent = time(duration);
    bar.style.transform = 'scaleX(' + (duration ? Math.min(1, pos / duration) : 0) + ')';
    if (!lyrics.length) return;
    syncedLyrics(TVPlayer.lineAt(lyrics, pos), pos);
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
      returnTo = activeDo();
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
    const active = activeDo();
    const slice = queueRows.slice(queuePage, queuePage + PAGE);
    drawer.innerHTML = '<div class="section"><h2>' + t('queue') + '</h2>' + button('close', '×', 'circle', t('close')) +
      '</div>' + slice.map((x, i) => row(remote ? x.track : x, i + queuePage, 'queue-', true, i + queuePage === current)).join('') +
      (!slice.length ? '<h2>' + t('empty') + '</h2>' : '') + pager(queuePage, queuePage + PAGE < queueRows.length, queueRows.length);
    focus(active && active.startsWith('queue-') && drawer.querySelector('[data-do="' + active + '"]') ?
      active : slice.length ? 'queue-' + (current >= queuePage && current < queuePage + PAGE ? current : queuePage) : 'close');
  }

  function transport(cmd) {
    if (!player) return;
    if (['volUp','volDown','mute','shuffle','repeat'].includes(cmd)) return player.control(cmd);
    if (remote && cmd === 'toggle' && player.status === 'playing') cmd = 'pause';
    if (remote && !session && !['pause','stop'].includes(cmd)) return fail({code:'startGuest'});
    if (!player.current && !remote) return toast(t('nothing_to_play'));
    player.control(cmd);
  }
  function act(cmd) {
    if (!cmd || typeof cmd !== 'string') return;
    const sep = cmd.indexOf('-');
    const key = sep < 0 ? cmd : cmd.slice(0, sep);
    const arg = sep < 0 ? '' : cmd.slice(sep + 1);
    const i = /^\d+$/.test(arg) ? Number(arg) : NaN;
    if (!drawer.hidden) {
      if (cmd === 'close' || cmd === 'queue') return closeQueue();
      if (key === 'queue') {
        const item = itemAt(queueRows, i);
        if (!item) return;
        const byEntry = remote && session && api.rights.includes('queue');
        if (byEntry && !Number.isSafeInteger(item.entry)) return;
        if (remote && !byEntry && !hasTrackId(item.track)) return;
        closeQueue();
        if (!remote) player.select(i);
        else if (byEntry) {
          const current = player;
          api.playEntry(item.entry).then(s => current.receive(s)).catch(fail);
        } else hostPlay('track', item.track.id);
      } else if (cmd === 'nextPage' || cmd === 'prevPage') {
        queuePage += cmd === 'nextPage' ? PAGE : -PAGE;
        renderQueue(queueIndex);
      }
      return;
    }
    if (view.type === 'pair') {
      if (cmd === 'lang') {
        lang = lang === 'ru' ? 'en' : 'ru';
        save();
        return refreshPairLabels();
      }
      if (cmd === 'pairRefresh') return startPairSession(revision);
      if (cmd === 'pairManual') return go({ type: 'setup' });
      return;
    }
    if (view.type === 'setup') {
      if (connecting) {
        cancelConnect();
        if (cmd === 'connect') return;
      }
      readDraft();
      if (cmd === 'pair') return go({ type: 'pair' });
      if (key === 'slot') return chooseSlot(arg);
      if (key === 'hostpick' && prefs.pool && prefs.pool.hosts[i]) {
        const picked = prefs.pool.hosts[i];
        return connectPoolList(orderedPoolHosts(picked.host), prefs.pool.token, TVApi.isLocalHost(picked.host));
      }
      if (cmd === 'manualMode') { manualSetup = true; view.focus = 'host'; return render(); }
      if (cmd === 'poolMode') { manualSetup = false; view.focus = 'hostpick-0'; return render(); }
      if (cmd === 'lang') {
        lang = lang === 'ru' ? 'en' : 'ru';
        save();
        view.focus = 'lang';
      } else if (cmd === 'connect') return connect();
      else if (cmd === 'forget') {
        delete prefs.pool;
        delete prefs.pc;
        delete prefs.pi;
        delete prefs.phone;
        save();
        if (player) {
          player.close();
          player = api = null;
          history = [];
        }
        manualSetup = false;
        draft = null;
        return go({ type: 'pair' }, true);
      } else return;
      return render();
    }

    if (key === 'kind') {
      view.kind = arg;
      view.offset = 0;
      view.focus = cmd;
      return render();
    }
    switch (cmd) {
      case 'retry': render(); break;
      case 'home': home(); break;
      case 'library': browse(view.kind || 'album'); break;
      case 'search': search(); break;
      case 'setup': draft = null; manualSetup = false; go({type:'setup'}); break;
      case 'now': openNow(); break;
      case 'queue': showQueue(); break;
      case 'dim': manualDim = true; tv.classList.add('dim'); break;
      case 'mix': mix(); break;
      case 'browse': browse(view.kind); break;
      case 'filter': search(view.kind, view.query); break;
      case 'all': case 'shuffleAll': playCollection(cmd === 'shuffleAll'); break;
      case 'prevPage': stepPage(-1); break;
      case 'nextPage': stepPage(1); break;
      case 'fullscreen': toggleLyrics(); break;
      case 'lyricPrev': case 'lyricNext':
        showLyricPage(lyricPage + (cmd === 'lyricNext' ? 1 : -1)); break;
      case 'find':
        if (view.query.trim()) browse(view.kind, view.query.trim());
        else toast(t('query'));
        break;
      case 'layout': searchLang = searchLang === 'ru' ? 'en' : 'ru'; view.focus = cmd; render(); break;
      case 'clear': view.query = ''; showQuery(); break;
      case 'delete': view.query = Array.from(view.query).slice(0, -1).join(''); showQuery(); break;
      case 'space': view.query = (view.query + ' ').slice(0, 60); showQuery(); break;
      default:
        if (key === 'key') { view.query = (view.query + cmd.slice(4)).slice(0, 60); showQuery(); }
        else if (key === 'pick' || key === 'row') {
          const item = itemAt(key === 'pick' ? picks : rows, i);
          if (!item) return;
          if (key === 'row' && (view.detail || view.kind === 'track')) startRows(i);
          else openItem(item, view.kind);
        } else transport(cmd);
    }
  }

  function edit(el) {
    el.blur();
    el.readOnly = false;
    el.focus({ preventScroll: true });
    el.click();
  }
  document.addEventListener('focusin', e => {
    const cmd = (e.target && e.target.dataset && e.target.dataset.do) || '';
    if (cmd.startsWith('row-')) {
      clearTimeout(previewTimer);
      const i = Number(cmd.slice(4));
      const previewEl = $('.preview');
      if (!previewEl) return;
      if (!previewEl.firstChild) preview(i);
      else if (!view.detail) previewTimer = setTimeout(() => {
        if (activeDo() === cmd) preview(i);
      }, 120);
    }
  });
  document.addEventListener('focusout', e => {
    if (e.target && e.target.tagName === 'INPUT') e.target.readOnly = true;
  });
  document.addEventListener('input', e => {
    if (connecting) cancelConnect();
    const target = e.target;
    const tokEl = $('[data-do=token]');
    if (target && target.dataset && target.dataset.do === 'host' && tokEl && prefs[slot] && draft && draft.host === prefs[slot].host &&
        tokEl.value === prefs[slot].token) {
      tokEl.value = '';
      toast(t('again'));
    }
  });
  document.addEventListener('click', e => {
    wake();
    const el = e.target && e.target.closest ? e.target.closest('[data-do]') : null;
    if (!el || !scope().contains(el)) return;
    if (el.tagName === 'INPUT') {
      if (connecting) cancelConnect();
      el.readOnly = false;
    }
    else act(el.dataset && el.dataset.do);
  });
  document.addEventListener('keydown', e => {
    const cmd = TVNav.action(e, drawer.hidden && view.type === 'search' ? view.query : undefined);
    const el = document.activeElement;
    const dim = tv.classList.contains('dim');
    wake();
    if (el && el.tagName === 'INPUT' && !el.readOnly) {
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
    if (cmd === 'delete' || cmd === 'space') return act(cmd);
    const active = activeDo();
    if (['left','right','up','down'].includes(cmd)) {
      if (drawer.hidden && view.type === 'home' && active === 'mix' && cmd === 'down')
        return focus('kind-' + view.kind);
      if (drawer.hidden && view.type === 'now') {
        if (active === 'toggle' && cmd === 'up') return focus('fullscreen');
        if (active === 'fullscreen' && cmd === 'down') return focus('toggle');
        if (active === 'fullscreen' && cmd === 'up') {
          const button = $('.lyricPager button:enabled');
          if (button && button.dataset) return focus(button.dataset.do);
        }
      }
      if (drawer.hidden && view.type === 'library' && page) {
        const target = TVNav.libraryTarget(active, cmd, rows.length, view.offset, page.more, view.detail);
        if (target === 'pageUp' || target === 'pageDown') return stepPage(target === 'pageUp' ? -1 : 1);
        if (target) return focus(target);
      }
      return TVNav.move(scope(), cmd);
    }
    if (e.repeat && !['forward','rewind','volUp','volDown'].includes(cmd)) return;
    if (cmd === 'ok') {
      if (el && el.tagName === 'INPUT') edit(el);
      else if (active && scope().contains(el)) el.click();
    } else if (cmd === 'back') back();
    else if (view.type !== 'setup' && view.type !== 'pair') {
      const shortcut = {red:'home', green:'search', yellow:'queue', blue:'setup'};
      if (shortcut[cmd]) act(shortcut[cmd]);
      else if (cmd === 'pageDown' || cmd === 'pageUp') {
        const step = cmd === 'pageDown' ? 1 : -1;
        if (drawer.hidden) stepPage(step);
        else if (queuePage + step * PAGE >= 0 && queuePage + step * PAGE < queueRows.length)
          act(step > 0 ? 'nextPage' : 'prevPage');
      }
      else transport(cmd);
    }
  });
  window.addEventListener('resize', resize);
  window.addEventListener('pagehide', () => { stopPairing(); if (player) player.close(); });
  document.addEventListener('visibilitychange', () => {
    if (document.hidden && player && !remote && player.audio) player.control('pause');
    if (!document.hidden) wake();
  });
  resize();
  setInterval(tick, 100);
  if (!hasSavedHost()) {
    go({ type: 'pair' }, true);
  } else {
    migrateLegacyPool();
    go({ type: 'setup' }, true);
    if (prefs.pool && prefs.pool.token && prefs.pool.hosts && prefs.pool.hosts.length) {
      connectPoolList(orderedPoolHosts(), prefs.pool.token);
    }
  }
})();

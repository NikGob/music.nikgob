import { Api } from './api.js'
import { Room } from './library.js'
import { Renderer } from './renderer.js'
import { Controls } from './input.js'
import { kinds, phrases, t, icons } from './ui.js'
import { sanitizeProfiles, readSessionTokens, saveSessionToken, removeSessionToken } from './storage.js'

const el = id => document.getElementById(id)
const settings = el('settings')
const storage = 'nikgob.spatial.'
function read(key,fallback) {
  try { return JSON.parse(localStorage.getItem(storage+key)) ?? fallback }
  catch { return fallback }
}
function write(key,value) {
  try { localStorage.setItem(storage+key,JSON.stringify(value)) }
  catch { fail({code:'storage'}) }
}
const s = new Room(read('language','ru'),fail)
const T = key => t(key,s.lang)
let messageTimer,attempt = 0
function errorText(error) {
  return T(error.status === 401 ? 'unauthorized' : phrases[error.code] ? error.code : 'error')
}
function fail(error) {
  const text = errorText(error)
  if (settings.open) { el('result').textContent = text; return }
  el('message').textContent = text
  el('message').hidden = false
  s.message = s.mode==='preview' ? '' : text
  clearTimeout(messageTimer)
  messageTimer = setTimeout(()=>{s.message='';el('message').hidden=true},4200)
}

const canvas = el('room')
let renderer
try { renderer = new Renderer(canvas,s) }
catch (error) {
  el('message').textContent = T('webgl')
  el('message').hidden = false
  throw error
}
const controls = new Controls(canvas,renderer,(id,hit)=>act(id,hit).catch(fail),fail)
s.player.sound.warmup()
canvas.addEventListener('webglcontextlost',event=>event.preventDefault())
canvas.addEventListener('webglcontextrestored',()=>{
  controls.renderer = renderer = new Renderer(canvas,s)
})

for (const node of document.querySelectorAll('[data-icon]')) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg','svg')
  svg.setAttribute('viewBox','0 0 24 24')
  svg.innerHTML = '<path fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d="'+icons[node.dataset.icon]+'"/>'
  node.prepend(svg)
}
function labels() {
  document.documentElement.lang = s.lang
  document.querySelectorAll('[data-label]').forEach(node=>{
    const text = T(node.dataset.label)
    if (node.dataset.icon) node.replaceChildren(node.querySelector('svg'),text)
    else node.textContent = text
  })
  document.querySelectorAll('[data-action]').forEach(node=>{
    const action = node.dataset.action
    node.title = T(action==='badge'?'settings':action==='lang'?'language':action)
    node.setAttribute('aria-label',node.title)
  })
  el('lang').textContent = el('locale').textContent = s.lang.toUpperCase()
  el('badge').textContent = s.player.api ? 'LAN' : T('connect')
  if (el('saved').options.length) el('saved').options[0].text = T('saved')
  el('saved').setAttribute('aria-label',T('saved'))
  document.querySelector('[data-action=dim]').classList.toggle('selected',s.dim)
}

const rawProfiles = read('profiles',null)
let profiles = sanitizeProfiles(rawProfiles)
if (Array.isArray(rawProfiles) && JSON.stringify(rawProfiles) !== JSON.stringify(profiles)) {
  try { localStorage.setItem(storage+'profiles',JSON.stringify(profiles)) } catch {}
}
function sessionStore() {
  try { return window.sessionStorage } catch { return null }
}
function profilesList() {
  el('saved').replaceChildren(new Option(T('saved'),''),
    ...profiles.map(p=>new Option(p.base,p.base)))
  el('profiles').hidden = !profiles.length
}
el('saved').onchange = () => {
  const saved = profiles.find(p=>p.base===el('saved').value)
  if (saved) {
    el('host').value = saved.base
    const store = sessionStore()
    const token = store ? readSessionTokens(store)[saved.base] : ''
    el('secret').value = token || ''
    el('remember').checked = Boolean(token)
  }
  attempt++
  el('result').textContent = ''
}
el('host').oninput = () => {
  el('secret').value = ''
  el('remember').checked = false
  el('saved').value = ''
}
el('pair').oninput = () => { attempt++; el('result').textContent = '' }
settings.onclose = () => { attempt++; canvas.focus() }
function setup() {
  if (controls.session) return fail({code:'exit'})
  controls.keys.clear()
  profilesList()
  const store = sessionStore()
  el('host').value = s.player.api?.base || ''
  el('secret').value = s.player.api?.token || ''
  el('remember').checked = Boolean(s.player.api?.base && store && readSessionTokens(store)[s.player.api.base])
  el('result').textContent = ''
  settings.showModal()
}
async function pair(test) {
  if (!el('pair').reportValidity()) return
  const serial = ++attempt
  el('result').textContent = T('loading')
  try {
    const api = new Api(el('host').value,el('secret').value.replace(/^Bearer +/i,''))
    const initial = await api.connect()
    if (serial!==attempt) return
    if (test) {
      el('result').textContent = T('success')+' · '+api.rights.join(', ')
      return
    }
    const remember = el('remember').checked
    if (remember) {
      profiles = [{base:api.base},...profiles.filter(p=>p.base!==api.base)]
      write('profiles',profiles)
    }
    const store = sessionStore()
    try {
      if (store && remember && api.actor === 'guest' && !api.rights.includes('library')) {
        saveSessionToken(store,api.base,api.token)
      } else if (store) removeSessionToken(store,api.base)
    } catch { fail({code:'storage'}) }
    s.reset(api,initial)
    settings.close()
    labels()
  } catch (e) { if (serial===attempt) fail(e) }
}
el('pair').onsubmit = e => {e.preventDefault(); pair(false)}
document.querySelectorAll('[data-action]').forEach(node=>{
  node.onclick = () => act(node.dataset.action).catch(fail)
})

async function act(id,hit={}) {
  const p = s.player
  if (kinds.includes(id)) return s.browse(id)
  if (id.startsWith('row')) return s.row(+id.slice(3))
  if (id.startsWith('card')) return s.browse('album','',hit.item)
  if (id.startsWith('key-')) {s.draft = (s.draft+id.slice(4)).slice(0,64); return}
  switch(id) {
    case 'lang':
      if (s.typing && !settings.open && hit.panel) s.letters = s.letters==='ru'?'en':'ru'
      else {
        s.lang = s.lang==='ru'?'en':'ru'
        write('language',s.lang)
        labels()
      }
      break
    case 'enter':
      s.reset()
      settings.close()
      labels()
      return p.control('toggle')
    case 'close': return settings.close()
    case 'forget':
      attempt++
      profiles = profiles.filter(p=>p.base!==el('saved').value)
      write('profiles',profiles)
      const store = sessionStore()
      try { if (store) removeSessionToken(store,el('saved').value) } catch { fail({code:'storage'}) }
      el('host').value = el('secret').value = ''
      profilesList()
      break
    case 'test': return pair(true)
    case 'badge': return setup()
    case 'route':
      if (!p.api) return setup()
      await p.route()
      if (s.kind==='queue') await s.browse('queue')
      break
    case 'preview': case 'vr': case 'mr': return controls.enter(id)
    case 'dim': s.dim = !s.dim; labels(); break
    case 'center': return controls.reset()
    case 'full': return document.fullscreenElement ? document.exitFullscreen() : document.documentElement.requestFullscreen()
    case 'back': return s.browse(s.kind,s.detail?s.query:'')
    case 'search': Object.assign(s,{draft:s.query,typing:true,letters:s.lang}); break
    case 'space': s.draft = (s.draft+' ').slice(0,64); break
    case 'erase': s.draft = s.draft.slice(0,-1); break
    case 'cancel': s.typing = false; break
    case 'clear': s.draft = ''; break
    case 'submit': return s.browse(s.kind,s.draft.trim())
    case 'more': if (!s.loading) await s.load(); break
    case 'up': case 'down': s.scroll(hit.panel,id==='up'?-1:1); break
    case 'follow': s.manual = null; break
    case 'line':
      if (s.lines[hit.row]?.start_ms != null && p.duration) {
        s.manual = null
        await p.control('seek',s.lines[hit.row].start_ms/p.duration)
      } else s.manual = hit.row
      break
    case 'previous': case 'next':
      if (hit.panel?.startsWith('card') && s.albums.length) {
        const dir = id==='next'?1:-1
        s.carousel = (s.carousel+dir+s.albums.length)%s.albums.length
        renderer.rotation = dir
        return
      }
      return p.control(id)
    default: return p.control(id,hit.ratio)
  }
}
labels()

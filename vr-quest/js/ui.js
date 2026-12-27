import { clamp } from './spatial.js'

export const phrases = {
  preview:['Превью','Preview'], connect:['Подключить','Connect'], demo:['Демо','Demo'],
  settings:['Подключение','Connection'], language:['Язык','Language'],
  host:['Адрес сервера','Server address'], token:['Токен доступа','Access token'],
  remember:['Сохранить гостевой токен только на время сеанса','Save guest token for this session only'],
  guestOnly:['Нужен гостевой токен','A guest token is required'],
  test:['Проверить связь','Test connection'], enter:['Войти в демо','Enter demo mode'],
  saved:['Профили','Profiles'], forget:['Удалить','Forget'], success:['Связь установлена','Connected'],
  move:['Обзор','Look around'], zoom:['Масштаб','Zoom'], space:['Пробел','Space'], play:['Пуск / Пауза','Play / Pause'],
  center:['По центру','Recenter'], full:['На весь экран','Fullscreen'], dim:['Кино','Cinema'],
  local:['Наушники','Headset'], remote:['Колонки','Room'], offline:['Нет связи','Offline'],
  library:['Медиатека','Library'], track:['Треки','Tracks'], album:['Альбомы','Albums'],
  playlist:['Плейлисты','Playlists'], queue:['Очередь','Queue'], search:['Поиск','Search'],
  lyrics:['Текст песни','Lyrics'], noLyrics:['Нет текста','No lyrics available'],
  sync:['Синхронно','Synced'], manual:['К строке','Follow'], plain:['Текст','Plain text'],
  empty:['Ничего не найдено','No results'], more:['Ещё','More'], back:['Назад','Back'],
  choose:['Выберите трек','Choose a track'], loading:['Загрузка…','Loading…'],
  address:['Проверьте адрес','Check the server address'], unauthorized:['Проверьте токен','Check your token'],
  needMedia:['Нужны права read и media','Requires read and media rights'],
  needPlayer:['Недостаточно прав на управление','Missing control rights'],
  noFile:['На сервере нет файла','No local file on host'], stream:['Ошибка воспроизведения','Playback failed'],
  network:['Сервер недоступен. Проверьте адрес, CORS и HTTPS.','Unreachable host. Check the address, CORS and HTTPS.'],
  invalid:['Неверный ответ сервера','Invalid server response'], timeout:['Сервер не отвечает','Request timed out'],
  error:['Ошибка запроса','Request failed'], xr:['WebXR недоступен. Откройте через HTTPS или localhost на Quest.','WebXR unavailable. Use HTTPS or localhost on Quest.'],
  exit:['Выйдите из XR для настройки','Exit XR for setup'], storage:['Хранилище недоступно','Storage unavailable'],
  webgl:['Требуется WebGL 2','WebGL 2 required'], close:['Закрыть','Close'], clear:['Сбросить','Clear'],
  previous:['Предыдущий','Previous'], next:['Следующий','Next'], shuffle:['Перемешать','Shuffle'],
  repeat:['Повтор','Repeat'], volume:['Громкость','Volume'], seek:['Перемотка','Seek']
}
export const t = (key,lang) => phrases[key]?.[lang === 'en' ? 1 : 0] ?? key
export const kinds = ['track','album','playlist','queue']
export const region = (id,x,y,w,h) => ({id,x,y,w,h})
const r = region
export const deck = [
  r('route',48,38,260,76), r('badge',434,38,232,76),
  r('mr',754,38,96,76), r('vr',850,38,96,76),r('dim',946,38,106,76),
  r('seek',91,752,918,82), r('shuffle',128,854,118,116), r('previous',289,854,118,116),
  r('toggle',473,835,154,154), r('next',693,854,118,116), r('repeat',854,854,118,116),
  r('volume',368,993,390,76)
]
export const tabs = kinds.map((id,i) => r(id,42+i*204,144,204,76))
export const keyboard = lang => (lang === 'ru'
  ? ['йцукенгшщзхъ','фывапролджэ','ячсмитьбюё'] : ['qwertyuiop','asdfghjkl','zxcvbnm'])
  .concat(['1234567890']).flatMap((row,i) =>
    [...row].map((letter,j) => r('key-'+letter,450+(j-row.length/2)*68,332+i*110,68,95)))
  .concat([r('lang',44,792,128,104),r('space',184,792,296,104),r('erase',492,792,138,104),r('submit',642,792,214,104)])
export function layout(panel, state) {
  if (panel === 'deck') return deck
  const ends = [r('up',576,898,120,80), r('down',718,898,120,80)]
  if (panel === 'lyrics') return [r('follow',580,40,274,84), ...ends]
  if (state.typing) return [r('cancel',34,35,100,92),r('clear',716,35,146,92),...keyboard(state.letters)]
  const rows = state.rows.map((_,i) => r('row'+i,42,255+125*i,816,116))
  if (state.more && rows.length < 5) rows.push(r('more',42,255+125*rows.length,816,116))
  return [...tabs, ...rows, ...ends, r('search',744,32,110,92),r('back',36,32,680,92)]
}
export function hit(regions,x,y) {
  const box = regions.find(b => x>=b.x && x<b.x+b.w && y>=b.y && y<b.y+b.h)
  return box && { id:box.id, ratio:clamp((x-box.x)/box.w), box }
}

// Edges for horizontal steps, timed repeat for scrolling. Pinch and trigger
// both use the WebXR select lifecycle, so one gesture fires once.
export function reduceInput(prev = {}, event) {
  const state = { ...prev }
  let action
  if (['pinchstart','selectstart'].includes(event.type) && !state.down) {
    state.down = true; action = 'press'
  } else if (['pinchend','selectend'].includes(event.type) && state.down) {
    state.down = false; action = 'release'
  } else if (event.type === 'squeezestart') action = 'center'
  else if (event.type === 'stick') {
    const {x,y,time} = event
    const vertical = Math.abs(y)>Math.abs(x)
    const v = vertical ? y : x
    if (Math.abs(v)<.35) state.held = ''
    if (Math.abs(v)>.65) {
      const key = vertical ? y>0?'down':'up' : x>0?'next':'previous'
      if (state.held !== key || (vertical && time >= state.repeatAt)) {
        action = key
        state.repeatAt = time + (state.held === key ? 155 : 370)
        state.held = key
      }
    }
  }
  return { state, action }
}
export function pulse(source) {
  source.gamepad?.hapticActuators?.[0]?.pulse?.(.25,23)?.catch(() => {})
}

export const icons = {
  headphones:'M3 16v-4a9 9 0 0 1 18 0v4 M3 13h4v8H5q-2 0-2-2z M21 13h-4v8h2q2 0 2-2z',
  speaker:'M4 3h16v18H4z M12 6v.2 M16 14a4 4 0 1 1-8 0 4 4 0 1 1 8 0',
  dim:'M20 15A9 9 0 0 1 9 3a9 9 0 1 0 11 12z',
  library:'M4 4v16 M9 4v16 M14 5l6 14',
  search:'M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0 M15 15l6 6',
  up:'M6 15l6-6 6 6', down:'M6 9l6 6 6-6', back:'M15 5l-7 7 7 7',
  lyrics:'M15 5a3 3 0 0 0-6 0v7a3 3 0 0 0 6 0z M5 10v2a7 7 0 0 0 14 0v-2 M12 19v3',
  shuffle:'M3 6h2c6 0 7 12 13 12h3m-3-3 3 3-3 3 M3 18h2q2 0 4-3 M15 7q1-1 3-1h3m-3-3 3 3-3 3',
  repeat:'M17 2l3 3-3 3 M20 5H8a5 5 0 0 0-5 5v2 M7 22l-3-3 3-3 M4 19h12a5 5 0 0 0 5-5v-2',
  play:'M6 3L21 12 6 21z',pause:'M5 4h5v16H5z M14 4h5v16h-5z',
  next:'M4 4l12 8L4 20z M17 4h3v16h-3z',previous:'M20 4L8 12l12 8z M7 4H4v16h3z',
  volume:'M3 9h4l5-5v16l-5-5H3z M16 8q4 4 0 8 M19 5q7 7 0 14',
  preview:'M2 4h20v13H2z M12 17v4 M8 21h8',
  vr:'M2 8q0-3 3-3h14q3 0 3 3v8q0 4-5 2l-5-3-5 3q-5 2-5-2z M7 10v2 M17 10v2',
  mr:'M12 2l9 5v10l-9 5-9-5V7z M3 7l9 5 9-5 M12 12v10',
  full:'M3 9V3h6 M15 3h6v6 M21 15v6h-6 M9 21H3v-6',
  center:'M4 12a8 8 0 1 1 16 0 8 8 0 1 1-16 0 M12 1v5 M12 18v5 M1 12h5 M18 12h5',
  settings:'M3 7h3m5 0h10 M3 17h10m5 0h3 M11 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0 M18 17a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0',
  move:'M2 12h20m-3-3 3 3-3 3 M5 9l-3 3 3 3 M12 2v20 M9 5l3-3 3 3 M9 19l3 3 3-3',
  zoom:'M5 9a7 7 0 0 1 14 0v6a7 7 0 0 1-14 0z M12 6v4',
  close:'M6 6l12 12 M18 6L6 18'
}

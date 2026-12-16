const records = [
  ['После заката','Северный свет','Тихий океан', 146.83,
    'За горизонтом тает день|И на воде дрожат огни|Город засыпает медленно|Мы плывём сквозь тишину|Там, где небо ближе к нам|Свет ложится на ладони|И волна уносит нас|До утра, до утра'],
  ['Lunar Drift','Aster Lane','Low Gravity', 110,
    'Pull the stars into focus|Let the window disappear|In the orbit of a whisper|I can feel the ocean here|We are weightless for a moment|With the daylight far below|All the islands turn to silver|And the moon begins to glow'],
  ['Глубина','Маяк','Синий час', 130.81,
    'Под водой|Свет звезды|Слышишь голос глубины|Тихий берег далеко|Дышит море так легко|Нам с тобой ещё плыть|По волнам за солнцем|За мечтой'],
  ['Slow Bloom','June Atlas','Petals', 164.81,
    'A little warmth|A breath of rain|The garden opens up again|A thousand colours in the air|The scent of summer everywhere|Close your eyes|Count to three|Let the morning come to me'],
  ['Невесомость','Орбита','Спутники', 123.47,
    'Один виток|И снова свет|Земля в окне|Оставит след|А между нами облака|И бесконечная река|Летит сквозь время|Наша музыка'],
  ['Copper Sky','Kite Echo','Soft Landing', 98,
    'Morning train|Run along the shore|Light the hills in gold|Leave the open door|Take the long way home|Through the quiet pines|Where the river bends|And the sunlight shines'],
  ['Тёплый ветер','Северный свет','Тихий океан', 174.61,
    'По песку|Босиком|Ветер песню напевает|Мы идём с тобой вдвоём|Мимо сосен у причала|По изгибу синей бухты|Там, где лето засыпало|Где весна ждала тепла'],
  ['Blue Hour','Aster Lane','Low Gravity', 155.56,
    'Deep blue|Late night|A line of light|Across the sky|A satellite|A quiet flight|You and I|Drifting by']
]

export const demo = records.map(([title, artist, album, hz, verse], i) => ({
  id: 'demo' + i, title, artists: [artist], album, album_id: album,
  art: [0,1,2,3,4,5,0,1][i], hz, local: true, duration_ms: (4 + i%3)*48000,
  lines: Array.from({length: 8*(4 + i%3)}, (_, n) => ({ start_ms: n*6000, text: verse.split('|')[n%8] }))
}))

export const mixes = [
  { id: 'evening', name: 'Golden Hour', tracks: [demo[0], demo[5], demo[3], demo[6]] },
  { id: 'space', name: 'Deep Space', tracks: [demo[1], demo[4], demo[2], demo[7]] }
]

// The voices end below 4 kHz. Render a short phrase at 12 kHz and let
// Web Audio resample and loop it without a JS scheduling timer.
export const demoRate = 12000
export function phrase(root) {
  const rate = demoRate
  const samples = new Float32Array(rate*12)
  const tau = Math.PI*2
  for (let chord = 0; chord < 4; chord++) {
    const base = root * [1,.75,.667,.889][chord]
    for (const [voice, ratio] of [.5,1,1.5,2,2.4,3,4.5,6,20].entries()) {
      const start = Math.round((chord*3 + Math.max(0, voice-3)*.375)*rate)
      const length = Math.round((voice < 4 ? 5 : 2.8)*rate)
      const step = tau*base*ratio/rate
      const gain = [.14,.089,.065,.044,.038,.03,.021,.014,.003][voice]
      // Sine recurrence keeps the inner loop free of transcendental calls.
      const scale = 2*Math.cos(step)
      let prev = -Math.sin(step), value = 0
      for (let n = 0; n < length; n++) {
        const t = n/length
        const tail = 1-t
        const env = voice < 4 ? 16*t*t*tail*tail : Math.min(1,t*55)*tail*tail*tail*tail*tail
        samples[(start+n)%samples.length] += gain*env*value
        const next = scale*value-prev
        prev = value
        value = next
      }
    }
  }
  return samples
}

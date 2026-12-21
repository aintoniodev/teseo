// Oráculo: ejecuta el motor original (engine.js de papero-engine) bajo Node y
// vuelca sus resultados en JSON y PPM para compararlos con el puerto en Rust.
// Es una herramienta de medida; `cargo test` no la necesita.
//
// Uso:
//   node medir.mjs <checkout-de-papero-engine> [--runs N] [--pixeles DIR] a.ppm b.ppm ...
//
// Cada PPM (P6) ya debe tener el tamaño con el que se mide. Imprime en stdout
// un JSON con `measure` de cada fichero, `register` sobre todos, y la mediana
// de tiempo de `measure` en N ejecuciones. Con --pixeles también escribe en DIR
// las etapas de píxeles que se pueden mover sin un canvas real: cleanScan,
// finishScan, project + cleanPhoto (solo páginas fotografiadas) y la geometría
// numérica de `compose`.
import fs from 'node:fs'
import path from 'node:path'
import vm from 'node:vm'

const args = process.argv.slice(2)
const checkout = args.shift()
let runs = 5
let pixelDir = null
const files = []
while (args.length) {
  const a = args.shift()
  if (a === '--runs') runs = Number(args.shift())
  else if (a === '--pixeles') pixelDir = args.shift()
  else files.push(a)
}
if (!checkout || !files.length) {
  console.error('uso: node medir.mjs <checkout> [--runs N] [--pixeles DIR] a.ppm ...')
  process.exit(2)
}

// engine.js es un IIFE que devuelve solo la API pública. Se le añade, al
// cargarlo, un objeto con las funciones internas que no exporta. El fichero
// original no se modifica.
const source = fs.readFileSync(path.join(checkout, 'engine.js'), 'utf8')
const marker = 'return __toCommonJS(index_exports);'
if (!source.includes(marker)) throw new Error('engine.js no tiene la forma esperada')
const patched = source.replace(
  marker,
  `return Object.assign({}, __toCommonJS(index_exports), { internals: {
     project, cleanScan, cleanPhoto, finishScan, finish, position, activeLayout, texture, inkProfile
   } });`,
)
class ImageDataShim {
  constructor(w, h) {
    this.width = w
    this.height = h
    this.data = new Uint8ClampedArray(w * h * 4)
  }
}
const context = { ImageData: ImageDataShim, console }
vm.createContext(context)
const Papero = vm.runInContext(patched + '\nPapero', context)
const { measure, register, defaults, internals } = Papero

function readPpm(file) {
  const buf = fs.readFileSync(file)
  let pos = 0
  const token = () => {
    while (buf[pos] === 0x20 || buf[pos] === 0x0a || buf[pos] === 0x0d || buf[pos] === 0x09) pos++
    if (buf[pos] === 0x23) {
      while (buf[pos] !== 0x0a) pos++
      return token()
    }
    const start = pos
    while (pos < buf.length && ![0x20, 0x0a, 0x0d, 0x09].includes(buf[pos])) pos++
    return buf.toString('latin1', start, pos)
  }
  if (token() !== 'P6') throw new Error(file + ': no es P6')
  const width = Number(token()), height = Number(token()), max = Number(token())
  if (max !== 255) throw new Error(file + ': maxval distinto de 255')
  pos++
  const data = new Uint8ClampedArray(width * height * 4)
  for (let i = 0; i < width * height; i++) {
    data[4 * i] = buf[pos + 3 * i]
    data[4 * i + 1] = buf[pos + 3 * i + 1]
    data[4 * i + 2] = buf[pos + 3 * i + 2]
    data[4 * i + 3] = 255
  }
  return { width, height, data }
}

function writePpm(file, image) {
  const { width, height, data } = image
  const head = Buffer.from(`P6\n${width} ${height}\n255\n`)
  const body = Buffer.alloc(width * height * 3)
  for (let i = 0; i < width * height; i++) {
    body[3 * i] = data[4 * i]
    body[3 * i + 1] = data[4 * i + 1]
    body[3 * i + 2] = data[4 * i + 2]
  }
  fs.writeFileSync(file, Buffer.concat([head, body]))
}

const clone = (image) => ({ width: image.width, height: image.height, data: new Uint8ClampedArray(image.data) })

// JSON no distingue Infinity/NaN ni arrays tipados; se normalizan aquí.
function plain(value) {
  return JSON.parse(
    JSON.stringify(value, (_, v) => {
      if (ArrayBuffer.isView(v)) return Array.from(v)
      if (typeof v === 'number' && !Number.isFinite(v)) return String(v)
      return v
    }),
  )
}

function median(values) {
  const a = values.slice().sort((x, y) => x - y)
  return a[a.length >> 1]
}

const images = files.map(readPpm)
const analyses = images.map((image) => measure(image))
const times = images.map((image) => {
  const ms = []
  for (let i = 0; i < runs; i++) {
    const t = process.hrtime.bigint()
    measure(image)
    ms.push(Number(process.hrtime.bigint() - t) / 1e6)
  }
  return ms
})
const sizes = images.map(({ width, height }) => ({ width, height }))
const layouts = register(analyses, sizes)

const out = { runs, files: [], register: plain(layouts) }
files.forEach((file, i) => {
  out.files.push({
    file: path.basename(file),
    width: images[i].width,
    height: images[i].height,
    measure: plain(analyses[i]),
    measure_ms_median: median(times[i]),
    measure_ms: times[i],
  })
})

if (pixelDir) {
  fs.mkdirSync(pixelDir, { recursive: true })
  const tone = { ...defaults, contrast: 30, deyellow: 45 }
  files.forEach((file, i) => {
    const name = path.basename(file, '.ppm')
    const analysis = analyses[i]
    const image = images[i]
    const report = { name, stages: [] }
    // Ángulo y desplazamientos pasan por f32 en el puerto (campo público
    // `f32`); se hace lo mismo aquí para que la comparación sea exacta.
    const a = { ...analysis, angle: Math.fround(analysis.angle), shift: Math.fround(analysis.shift), unrotatedShift: Math.fround(analysis.unrotatedShift) }
    if (analysis.stock && !analysis.capture) {
      const cleaned = clone(image)
      internals.cleanScan(cleaned, a)
      writePpm(path.join(pixelDir, name + '.limpio.ppm'), cleaned)
      report.stages.push('limpio')
      for (const [label, options] of [['tono', tone], ['tonoPorDefecto', defaults]]) {
        const toned = clone(cleaned)
        internals.finishScan(toned, a.paper, a.ink, options)
        writePpm(path.join(pixelDir, name + '.' + label + '.ppm'), toned)
        report.stages.push(label)
      }
    }
    if (analysis.capture && analysis.corners) {
      // Camino "rectify" de compose: la proyección y la limpieza son puras.
      const layout = layouts[i]
      const options = { ...defaults }
      const { w, h } = { w: image.width, h: image.height }
      const { angle, shift } = internals.position(a, options, {})
      const active = internals.activeLayout(options, layout)
      const factor = active?.size ? active.size.width / active.size.height : w / h
      const edge = Math.max(w, h)
      const width = Math.max(1, Math.round(edge * Math.min(factor, 1)))
      const height = Math.max(1, Math.round(edge * Math.min(1 / factor, 1)))
      const sx = active?.width ?? 1, sy = active?.height ?? 1
      const dx = (shift / 100) * width * (analysis.capture ? 1 : sx)
      const dy = (active?.offset ?? 0) * height * sy
      const geometry = { width, height, sx, sy, dx, dy, angle: angle * (Math.PI / 180) }
      const strength = 1
      const result = internals.finish(clone(image), a, { tone: options, geometry, cleanup: strength })
      writePpm(path.join(pixelDir, name + '.fotografia.ppm'), result)
      const sinTono = internals.finish(clone(image), a, { tone: { ...options, sharpen: 0, showThrough: false }, geometry, cleanup: 0 })
      writePpm(path.join(pixelDir, name + '.proyectado.ppm'), sinTono)
      report.stages.push('fotografia', 'proyectado')
      report.geometry = geometry
    }
    if (!analysis.capture && analysis.box && analysis.corners) {
      // Camino "rectify" de una página escaneada con filetes: `restorePage`
      // registra la página sola y sin tamaño.
      const layout = register([analysis])[0]
      const options = { ...defaults }
      const { w, h } = { w: image.width, h: image.height }
      const { angle, shift } = internals.position(a, options, {})
      const active = internals.activeLayout(options, layout)
      const factor = active?.size ? active.size.width / active.size.height : w / h
      const edge = Math.max(w, h)
      const width = Math.max(1, Math.round(edge * Math.min(factor, 1)))
      const height = Math.max(1, Math.round(edge * Math.min(1 / factor, 1)))
      const sx = active?.width ?? 1, sy = active?.height ?? 1
      const geometry = { width, height, sx, sy, dx: (shift / 100) * width * sx, dy: (active?.offset ?? 0) * height * sy, angle: angle * (Math.PI / 180) }
      const cleaned = clone(image)
      internals.cleanScan(cleaned, a)
      writePpm(path.join(pixelDir, name + '.restauradoUno.ppm'), internals.finish(cleaned, a, { tone: options, geometry, cleanup: 0 }))
      report.stages.push('restauradoUno')
    }
    {
      // Geometría numérica de compose (válida también cuando se dibuja con canvas).
      const layout = layouts[i]
      report.position = plain(internals.position(a, defaults, {}))
      report.activeLayout = plain(internals.activeLayout(defaults, layout) ?? null)
    }
    out.files[i].pixels = report
  })
}
process.stdout.write(JSON.stringify(out))

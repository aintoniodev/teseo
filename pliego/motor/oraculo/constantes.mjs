// Convierte la salida del oráculo en las constantes de `tests/oraculo.rs`.
// Uso: node constantes.mjs o.json DIR_PIXELES > constantes.rs
import fs from 'node:fs'
import path from 'node:path'

const [json, dir] = process.argv.slice(2, 4)
const o = JSON.parse(fs.readFileSync(json, 'utf8'))

function fnv(buf) {
  let h = 0xcbf29ce484222325n
  for (const b of buf) h = ((h ^ BigInt(b)) * 0x100000001b3n) & 0xffffffffffffffffn
  return '0x' + h.toString(16).padStart(16, '0')
}
function pixels(file) {
  const buf = fs.readFileSync(file)
  let pos = 0, fields = 0
  while (fields < 4) { while (buf[pos] <= 32) pos++; while (buf[pos] > 32) pos++; fields++ }
  return buf.subarray(pos + 1)
}
const num = (x) => (Number.isInteger(x) ? x.toFixed(1) : String(x))
const bounds = (b) => (b ? `Some([${num(b.left)}, ${num(b.top)}, ${num(b.right)}, ${num(b.bottom)}])` : 'None')

console.log('// Generado por oraculo/constantes.mjs a partir de oraculo/medir.mjs.')
console.log('const GOLDEN: &[Golden] = &[')
o.files.forEach((f, i) => {
  const m = f.measure
  const name = f.file.replace('.ppm', '')
  const stages = (f.pixels?.stages ?? []).map((s) => {
    const p = pixels(path.join(dir, `${name}.${s}.ppm`))
    return `("${s}", ${fnv(p)})`
  })
  const reg = o.register[i]
  console.log('    Golden {')
  console.log(`        name: "${name}",`)
  console.log(`        angle: ${num(Math.fround(m.angle))},`)
  console.log(`        shift: ${num(Math.fround(m.shift))},`)
  console.log(`        unrotated_shift: ${num(Math.fround(m.unrotatedShift))},`)
  console.log(`        review: ${m.review},`)
  console.log(`        paper: [${m.paper.map(num).join(', ')}],`)
  console.log(`        grain: ${num(m.stock?.grain ?? -1)},`)
  console.log(`        bbox: ${bounds(m.box)},`)
  console.log(`        print: ${bounds(m.print)},`)
  console.log(`        ruled: ${!!m.ruled},`)
  console.log(`        capture: ${!!m.capture},`)
  console.log(`        aspect: ${num(m.aspect)},`)
  console.log(`        layout: ${reg ? `Some([${num(reg.width)}, ${num(reg.height)}, ${num(reg.offset)}])` : 'None'},`)
  console.log(`        stages: &[${stages.join(', ')}],`)
  console.log('    },')
})
console.log('];')

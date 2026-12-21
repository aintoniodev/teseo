// Compara el JSON del oráculo (medir.mjs) con el de Rust (examples/medir.rs).
// Uso: node comparar.mjs oraculo.json rust.json [--tol 1e-9]
import fs from 'node:fs'

const [a, b] = process.argv.slice(2, 4)
const tolIndex = process.argv.indexOf('--tol')
const tol = tolIndex > 0 ? Number(process.argv[tolIndex + 1]) : 1e-9
const oracle = JSON.parse(fs.readFileSync(a, 'utf8'))
const rust = JSON.parse(fs.readFileSync(b, 'utf8'))
const f32 = new Set(['angle', 'shift', 'unrotatedShift'])

function flatten(value, path, out) {
  if (value === null || value === undefined) out[path] = null
  else if (Array.isArray(value) || ArrayBuffer.isView(value)) {
    for (let i = 0; i < value.length; i++) flatten(value[i], path + '[' + i + ']', out)
    if (value.length === 0) out[path + '[]'] = 0
  } else if (typeof value === 'object') for (const k of Object.keys(value)) flatten(value[k], path ? path + '.' + k : k, out)
  else out[path] = value
  return out
}

let total = 0
let exact = 0
let worst = 0
const lines = []
for (const file of oracle.files) {
  const other = rust.files.find((f) => f.file === file.file)
  if (!other) { lines.push(file.file + ': falta en Rust'); continue }
  const x = flatten(file.measure, '', {})
  const y = flatten(other.measure, '', {})
  const keys = new Set([...Object.keys(x), ...Object.keys(y)])
  const groups = {}
  for (const k of keys) {
    const group = k.replace(/\[\d+\]/g, '[]')
    const g = (groups[group] ??= { n: 0, same: 0, max: 0, missing: 0 })
    g.n++
    total++
    let u = x[k], v = y[k]
    // El original omite `ruled` en las capturas fotográficas: es lo mismo que falso.
    if (k === 'ruled' && u === undefined && v === false) u = false
    if (u === undefined || v === undefined) { if (u !== v && !(u === null && v === undefined)) g.missing++; continue }
    if (f32.has(k)) u = Math.fround(u)
    if (typeof u === 'number' && typeof v === 'number') {
      const d = Math.abs(u - v)
      g.max = Math.max(g.max, d)
      if (d <= tol * Math.max(1, Math.abs(u))) { g.same++; exact++ } else { /* distinto */ }
      worst = Math.max(worst, d)
    } else if (u === v) { g.same++; exact++ } else g.missing++
  }
  lines.push('## ' + file.file)
  for (const [k, g] of Object.entries(groups)) {
    lines.push(`${k.padEnd(28)} ${String(g.same).padStart(5)}/${String(g.n).padEnd(5)} max|d|=${g.max.toExponential(2)}${g.missing ? '  DISTINTO/FALTA=' + g.missing : ''}`)
  }
  lines.push(`tiempo oráculo ${file.measure_ms_median} ms, Rust ${other.measure_ms_median} ms`)
}
{
  const x = flatten(oracle.register, '', {}), y = flatten(rust.register, '', {})
  let n = 0, same = 0, max = 0
  for (const k of new Set([...Object.keys(x), ...Object.keys(y)])) {
    n++
    const d = typeof x[k] === 'number' && typeof y[k] === 'number' ? Math.abs(x[k] - y[k]) : x[k] === y[k] ? 0 : Infinity
    max = Math.max(max, d)
    if (d <= tol * Math.max(1, Math.abs(x[k] ?? 0))) same++
  }
  total += n
  exact += same
  lines.push(`## register: ${same}/${n} campos, max|d|=${max.toExponential(2)}`)
}
console.log(lines.join('\n'))
console.log(`\ncampos iguales: ${exact}/${total}, diferencia máxima ${worst.toExponential(2)}`)

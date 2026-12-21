// Compara dos directorios de PPM con los mismos nombres.
// Uso: node comparar_pixeles.mjs dir_oraculo dir_rust
import fs from 'node:fs'
import path from 'node:path'

const [a, b] = process.argv.slice(2, 4)
function read(file) {
  const buf = fs.readFileSync(file)
  let pos = 0
  const token = () => {
    while (buf[pos] <= 32) pos++
    const start = pos
    while (buf[pos] > 32) pos++
    return buf.toString('latin1', start, pos)
  }
  token()
  const w = Number(token()), h = Number(token())
  token()
  return { w, h, data: buf.subarray(pos + 1) }
}

console.log('etapa'.padEnd(34), 'bytes distintos', ' |d| máx', ' |d| medio  PSNR')
for (const f of fs.readdirSync(a).filter((n) => n.endsWith('.ppm')).sort()) {
  const other = path.join(b, f)
  if (!fs.existsSync(other)) { console.log(f.padEnd(34), 'falta en Rust'); continue }
  const x = read(path.join(a, f)), y = read(other)
  if (x.w !== y.w || x.h !== y.h) { console.log(f.padEnd(34), `tamaño ${x.w}x${x.h} contra ${y.w}x${y.h}`); continue }
  let diff = 0, max = 0, sum = 0, sq = 0
  for (let i = 0; i < x.data.length; i++) {
    const d = Math.abs(x.data[i] - y.data[i])
    if (d) { diff++; sum += d; sq += d * d; if (d > max) max = d }
  }
  const psnr = sq === 0 ? Infinity : 10 * Math.log10((255 * 255) / (sq / x.data.length))
  console.log(f.padEnd(34), `${diff}/${x.data.length}`.padEnd(16), String(max).padEnd(7), (sum / x.data.length).toFixed(5).padEnd(10), psnr.toFixed(2))
}

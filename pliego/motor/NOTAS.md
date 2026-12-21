# pliego-motor: notas de medida

Port a Rust de papero-engine (commit 1092297, © 2026 Josh Puckett, licencia MIT;
conservar ese aviso al redistribuir). Solo `std`, sin `unsafe`.

## Qué es fiel

Cada módulo de TypeScript tiene su equivalente (`alignment`, `paper`,
`surround`, `sheet`, `distant`, `plate`, `rules`, `registration`, `projection`,
`clean`, `tone`) y reproduce la semántica numérica de JavaScript de la que
depende el resultado: `Math.round` (empates hacia +inf), `toFixed(2)`,
escrituras en `Uint8ClampedArray` (redondeo al par) y en `Uint8Array` (módulo
256), `Float32Array` con aritmética en f64, `Math.min/max` que propagan NaN,
lecturas fuera de rango que dan `undefined`, `Math.imul`, `x|0`.

Comparación con el original ejecutado en Node (`oraculo/medir.mjs`, carga el
`engine.js` del checkout sobre un `ImageData` simulado), mismos píxeles de
entrada:

| Conjunto | Qué se compara | Resultado |
| --- | --- | --- |
| floral y vivarium (960x1440 y 961x1440) | todos los campos numéricos de `measure` y `register` (10 446) | 10 446 iguales, diferencia máxima 0 |
| 18 páginas sintéticas (planas y fotografías) | `measure` y `register` (315 172 campos) | 315 172 iguales, diferencia máxima 2,2e-16 (`capture.scale`) |
| floral y vivarium | `cleanScan`, `finishScan` (dos juegos de ajustes), 6 PPM | 0 bytes distintos |
| 16 planas + 2 fotografías sintéticas | las mismas etapas y, en fotografías, `project` + `cleanPhoto` + `finishScan` (52 PPM) | 0 bytes distintos |
| vivarium | `restorePage` completo (camino `rectify`) | 0 bytes distintos |

Notas de la comparación:

- `angle`, `shift` y `unrotatedShift` son `f32` en la API pública; el oráculo
  los pasa por `Math.fround` antes de las etapas de píxeles.
- El original omite `ruled` en las capturas fotográficas; se trata como falso.
- `tests/oraculo.rs` repite la comparación sin Node: cuatro páginas generadas
  en la prueba, cifras del oráculo incrustadas y FNV-1a de cada etapa.

## Qué no se puede comparar

El camino de `compose` que no rectifica (páginas planas sin filetes ni
fotografía) dibuja con `canvas.drawImage` en el navegador. Node no tiene canvas
y el remuestreo exacto depende del navegador, así que ahí no hay oráculo. Se usa
un remuestreador propio (giro, escala y traslación en un solo paso, cobertura de
borde suave, relleno con el papel y su grano). Con traslación entera copia los
píxeles tal cual. La "limpieza" con intensidad menor que 100 se hace limpiando
con esa intensidad, que equivale a mezclar con opacidad salvo en saturaciones.

Las salidas guardadas en `examples/*-restored.webp` no sirven de referencia:
frente a ellas, floral da 36,8 dB y vivarium 26,1 dB (39,1 dB si se desplaza 2
píxeles en vertical). El `engine.js` de este commit ejecutado en Node da para
vivarium exactamente los mismos bytes que Pliego y los mismos 26,1 dB frente al
ejemplo guardado, de modo que el ejemplo procede de otra versión del motor.

## Qué difiere y por qué (`Settings`)

| Opción | Faithful | Por defecto | Medida |
| --- | --- | --- | --- |
| `resample` | `Bilinear` | `Mitchell` | ver banco |
| `parabolic` | no | no | no mejora, queda disponible |
| `measure_edge` | 1440 | 1440 | igual que `analyzePage` |
| `threads` | 0 (auto o `PLIEGO_THREADS`) | igual | el resultado no cambia |

- La reducción a 1440 px usa promedio por área exacto. `drawImage` del navegador
  no es reproducible; las páginas del orden de 1440 px o menos no se reducen.
- El tope de 2048 px está en `demo.js`, no en el motor: `restore` sale al
  tamaño de entrada y no hay nada que quitar.
- Con una sola página `restore_page` registra sin tamaños, igual que el original.

## Banco (`examples/banco.rs`)

Páginas sintéticas de 720x960 (4 estilos x 9 giros entre -4,7 y 4,9 grados, una
serie limpia y otra con sombra, manchas, ruido y transparencia del reverso) y 5
fotografías sobre una mesa. La verdad es la misma página recta dibujada sin
remuestreo.

Error de ángulo en grados (original = `engine.js` en Node sobre los mismos PPM):

| Grupo | Original media / peor | Pliego fiel media / peor | Pliego parabólico media / peor |
| --- | --- | --- | --- |
| planas limpias (36) | 0,0019 / 0,0200 | 0,0019 / 0,0200 | 0,0028 / 0,0170 |
| planas degradadas (36) | 0,0019 / 0,0200 | 0,0019 / 0,0200 | 0,0028 / 0,0160 |
| fotografías (5) | 0,0273 / 0,1152 | 0,0273 / 0,1152 | 0,0280 / 0,1185 |

El port fiel es idéntico al original, como era de esperar. El error ya está por
debajo del paso de 0,01 grados con que el original redondea, y el ajuste
parabólico no lo reduce (media peor, extremos casi iguales): no se activa.

PSNR frente a la verdad, media de las páginas planas (dB). "Solo giro" corrige
únicamente la inclinación; "completo" usa los ajustes por defecto sin centrar ni
igualar márgenes, con la verdad reescalada al color de papel medido para no
contar ese sesgo.

| Configuración | Solo giro | Completo |
| --- | --- | --- |
| sin corregir | 13,41 | 13,67 |
| Bilinear (suelo del original) | 27,99 | 28,45 |
| Mitchell | 28,41 | 28,81 |
| CatmullRom | 28,83 | 28,67 |
| Lanczos3 | 29,18 | 28,69 |

Mitchell gana en el proceso completo (+0,36 dB sobre bilineal) y es el valor
por defecto. Lanczos3 gana solo en giro (+1,19 dB) pero con nitidez y limpieza
queda 0,12 dB por debajo de Mitchell. Lo de "original" en esta tabla es el
bilineal: el canvas del navegador no se puede medir. Las páginas con filetes
(`reglada`) pasan por la proyección, siempre bilineal, y rinden unos 3 dB menos
que las demás (26,3 a 27,7 dB frente a 29 a 31 en solo giro); no se ha probado
otro núcleo ahí.

## Tiempos (`examples/tiempos.rs`, mediana en ms)

La máquina estaba compartida con otro agente compilando (carga de 16 a 21 en 10
núcleos), así que las cifras son ruidosas: se da el rango de varias tandas.

| Página | `measure` original (Node) | `analyze_page` 1 hilo | Aceleración | `restore` 1 hilo | `restore` auto (10 hilos) |
| --- | --- | --- | --- | --- | --- |
| floral 960x1440 | 1138 | 26 a 40 | 28x a 44x | 100 a 150 | 22 a 31 |
| vivarium 961x1440 | 868 | 23 a 42 | 21x a 37x | 67 a 104 | 15 a 25 |
| sintética 2400x3200 | | 115 (reduce a 1440) | | 1136 | 234 |

Objetivo de 10x en `analyze_page` sobre 1440 px: cumplido sin hilos. La medida
en sí no está paralelizada (solo la reducción); `restore` sí reparte filas.

## Limitaciones

- Camino de canvas no verificable (ver arriba); Mitchell es una elección
  medida en sintéticas, no una imitación demostrada del navegador.
- Las fotografías de las pruebas son sintéticas (mesa de rectángulos, sin
  sombras propias ni desenfoque); no se probaron escaneos fotografiados reales
  distintos de los dos ejemplos, que no son fotografías.
- `restore` copia la imagen a RGBA y la limpieza trabaja sobre otra copia: unas
  tres a cuatro veces el tamaño de la página en memoria.
- Los tests de hash comparan bytes y dependen de que `sin`/`cos` den lo mismo
  que V8 en la plataforma; en la máquina de medida coinciden.

## Raro en el original

- `register` devuelve un registro disperso: las páginas sin diseño quedan
  `undefined`.
- `describe` decide el recurso de reserva por identidad de objeto
  (`frame === initial`).
- La búsqueda de vecinos de 8 direcciones usa índices lineales y salta de un
  borde al opuesto; `ridge` cuenta votos en un `Uint8Array` que da la vuelta.
- Varias lecturas fuera de rango de arrays tipados dan `undefined` y el
  resultado depende de cómo compara NaN.
- `measure` tarda de 0,9 a 1,1 s por página de 1440 px en Node.

## Reproducir

```sh
export PATH=$HOME/.cargo/bin:$PATH
cd pliego
cargo test -j4 -p pliego-motor
cargo fmt -p pliego-motor --check
cargo clippy -j4 -p pliego-motor --all-targets -- -D warnings
# oráculo (<checkout> es el directorio con src/engine.js del original)
dwebp -ppm <checkout>/examples/floral.webp -o floral.ppm
node motor/oraculo/medir.mjs <checkout> --runs 5 --pixeles px floral.ppm vivarium.ppm > o.json
cargo run --release -p pliego-motor --example medir -- floral.ppm vivarium.ppm > r.json
node motor/oraculo/comparar.mjs o.json r.json
cargo run --release -p pliego-motor --example pixeles -- rpx floral.ppm vivarium.ppm
node motor/oraculo/comparar_pixeles.mjs px rpx
# páginas sintéticas y banco
cargo run --release -p pliego-motor --example sintetico -- syn
cargo run --release -p pliego-motor --example banco -- --escribir b   # escaneos para el oráculo
node motor/oraculo/medir.mjs <checkout> b/*.ppm > ob.json
cargo run --release -p pliego-motor --example banco -- --oraculo ob.json
cargo run --release -p pliego-motor --example tiempos -- --runs 11 floral.ppm vivarium.ppm
# constantes de tests/oraculo.rs
cargo run --release -p pliego-motor --example sintetico -- oro --oro
node motor/oraculo/medir.mjs <checkout> --pixeles oro/px oro/oro-*.ppm > oro/o.json
node motor/oraculo/constantes.mjs oro/o.json oro/px
```

# Principios 1: mapa de coste, código máquina y una idea cada vez

Método de ts-rattle aplicado a Teseo. Base `b00a590`, corpus `outn5` a 992 px.

## Cómo se midió

- Binario con LTO y `debug=line-tables-only`, sin `strip`. Frente a `teseo_int3` las instrucciones coinciden dentro del ruido (±1,5 %), salvo enigma, que dio +11,6 % en una pasada y varía mucho entre ejecuciones del mismo binario. La sección de código difiere en 128 bytes.
- `sample` cada 1 ms sobre una copia con otro UUID y sin símbolos (con símbolos funde las hojas de una función y se pierde lo incrustado). Direcciones traducidas con `atos -i` contra el binario con líneas. El proceso espera en una FIFO, desde una biblioteca inyectada, hasta que el muestreador está dentro. `xctrace` no está instalado.
- Una muestra es tiempo de un hilo que no está bloqueado, incluido el que espera CPU: con carga 50-80 en 10 núcleos sirve para repartir, no para cronometrar. No son instrucciones.
- Guiones en `/tmp/teseo_zz/pr/`: `mapa.py`, `recoge.sh`, `anota.py`, `ciclo.sh`, `ins.py`, `bytes.sh`.

## Mapa

Porcentaje de las muestras activas de cada sesión, por función de origen (con lo incrustado).

| Sesión | Sin atribuir | Lo que más pesa |
|---|---:|---|
| gigapixel | 0,5 % | `marker::resolve` 29, `marker_batch` 14, `copy_combined_match` 7, `copy_short_or_literal_u16` 6 |
| abismo | 1,7 % | espera activa (`Signal::spin_until`) 37, `marker_batch` 5 |
| helipuerto | 0,4 % | números (`quick::number`, `parse::number`, `swar_digits`) 18, flate en paralelo unos 35 |
| cebolla | 0,8 % | `band::commit` 49, `circle_bounds` 15, `Pixels::add` 18 (con su clausura) |
| enigma | 0,3 % | rondas NEON (`sys::step`) 88 |
| ovillo | 0,8 % | `density::line::walk` 55, `check::cut` 13 |
| malla | 1,3 % | `has_uncovered_raw` 10, `decode_row` 6, `process_cell` 6 |
| infinito | 0,3 % | `flate::decode_fast` 14, espera 12 |
| firmamento | 2,1 % | `trap::block` 12, `trap_cycle::build` 10, `classify` 10 |

Suma, con el mismo peso por sesión: `sys::step` 9,8; `line::walk` 6,1; `band::commit` 5,4; `marker::resolve` 4,8; espera en `spin_until` 4,7; `marker_batch` 3,0.

## Ideas que quedan

| Idea | Sesión | Instrucciones | Ciclos |
|---|---|---:|---:|
| `circle_bounds`: la subfila se convierte a `f32` por `u32`, en vectores | cebolla | -2,09 % | -2,0 % |
| `commit`: rebanadas con `zip`, sin comprobar índices en cada subfila | cebolla | -13,02 % | -10,8 % |

Las dos juntas frente a `teseo_int3`: cebolla 14.525 -> 12.335 M (-15,1 %), 2.648 -> 2.307 M de ciclos (-12,9 %).

Las otras ocho sesiones, una pasada de cada binario: gigapixel -0,08 %, abismo -1,21 %, helipuerto -0,31 %, enigma -5,67 %, ovillo -0,12 %, malla +0,17 %, infinito -0,72 %, firmamento +0,23 %. No pasan por el código cambiado: es ruido (enigma ha dado en la propia base de 8.664 a 17.912 M).

Identidad de bytes (`bytes.sh`): comparaciones de `outn5` y `outn6` a 700, 992, 1000 y 1008 px (sin gigapixel): 104 con los hilos por defecto y 52 (solo `outn5`) con 1, 2, 3 y 10 hilos. 0 distintas.

## Miradas en el código máquina y no tocadas

Ninguna se probó: no tienen cifra propia.

- `sys::step` (enigma): seis instrucciones por vector y ronda, las que piden las operaciones. No sobra ninguna carga de la pila.
- `marker::resolve` (gigapixel): unas 3 instrucciones por valor, sin comprobaciones de índice (la tabla se indexa con `u16`). Menos exige NEON (`unsafe` fuera de `sys.rs`).
- `line::walk` (ovillo): dos comprobaciones de índice por celda escrita, unas 4 de 24 instrucciones. LLVM no puede relacionar las dos filas y no vimos forma segura de juntarlas.
- `Pixels::add` (cebolla): el tramo largo ya va vectorizado; las muestras se van en la carga (caché).
- `eval_chunk::new_zero` (firmamento): memset y reserva por tanda; pesa en muestras, pocas instrucciones.
- `marker_batch`, `decode_fast` (flate): estado en registros y una sola comprobación redundante al rellenar; ya muy trabajados.
- Atómicos dentro de bucles calientes, divisiones: no vimos ninguno en los tramos mirados.

## Ciclo de prueba

`ciclo.sh TAG [sesiones]` no llega a los 5 minutos en esta máquina cargada. Compilar con LTO tardó entre 9 y 19 minutos, más la cola de los tres turnos (hasta 20 minutos). Las instrucciones de una sesión, menos de 1 minuto. `bytes.sh` (cuatro lados y cinco cuentas de hilos), decenas de minutos. Lo que limita es la compilación y la cola. Para acortar: compilar dos ideas de sesiones distintas en un binario y repartir por sesión, o dos LTO a la vez en directorios distintos.

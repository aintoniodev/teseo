# Hilos 2b: las tuberías de inflado no deben depender de lo que tarda un hilo en despertar

Base: `main` + PR 109 (6ec7083). Máquina: M5 (4+6 núcleos) **con carga de 10 a 28 durante
todas las medidas** (otros agentes compilando y midiendo): los mínimos valen, las medias no.

## Qué cambia

- `src/handoff.rs` (nuevo, sin `unsafe`): `Signal`, un `Condvar` con época. Quien espera gira
  40 µs mirando la época antes de dormir; quien avisa lo hace con el cerrojo tomado, así que
  no se pierde ningún aviso.
- `chain.rs`: solo se avisa a quien duerme si hay algo que hacer (`sleepers_have_work`). Con
  la cola de bytes en vuelo llena, los productores no despiertan hasta que baja a la **mitad**;
  mientras, trabajan los despiertos con esa mitad de margen. El plan que la cadena espera, las
  entregas, las repeticiones, el fin del flujo y los errores avisan siempre.
- El consumidor en orden (`ordered.rs`), si el siguiente trozo no está, **ayuda**: toma trabajo
  (`run_work`, extraído de `worker_loop`) en vez de dormir.
- Los hilos salen del pool (`pool::run_workers` en `run_pipeline`, `pool::scoped` en el modo
  en orden) y no de `std::thread::scope` por página.
- Malla: tope de bytes en vuelo de 12 a 16 MiB (la mitad, 8 MiB, son ~6 ms de lo que
  consume el relleno a 1,3 GB/s). Con 26 MiB cubriría 10 ms pero la memoria sube a ~130 MB.
- `stream_image.rs` no crea hilos propios: su inflado es `inflate_chunks`, o sea `run_pipeline`.

## 1. Quién duerme y por qué

Sitio = por qué no había trabajo. «Tope» = la cola de bytes en vuelo llena; «sin plan» = cola
vacía; «otro» = había plan y no se eligió; «consumidor» = el lector en orden espera un trozo.
Veces y milisegundos dormidos, sumados entre hilos, por página.

| Sesión, retraso | Sitio | Antes | Después |
|---|---|---|---|
| `gigapixel`, 0 | tope | 3 256 · 3 460 ms | 1 484 · 2 099 ms |
| | sin plan | 84 · 38 ms | 56 · 44 ms |
| | otro | 103 · 133 ms | 30 · 40 ms |
| `gigapixel`, 5 ms | tope | 932 · 6 996 ms | 597 · 3 706 ms |
| | sin plan / otro | 16 · 88 / 24 · 152 ms | 12 · 53 / 18 · 89 ms |
| `malla`, 0 | tope | 608 · 365 ms | 605 · 314 ms |
| | sin plan | 146 · 27 ms | 82 · 23 ms |
| `malla`, 5 ms | tope | 109 · 601 ms | 95 · 455 ms |
| | sin plan | 10 · 54 ms | 12 · 69 ms |
| `abismo`, 0 (en orden) | tope / consumidor | no medido | 990 · 551 ms / 88 · 26 ms |
| `abismo`, 5 ms | consumidor | no medido | 1 · 5 ms |

Quien duerme en «tope» es quien **sobra**: la etapa que manda (el plan que espera la cadena)
se emite aunque la cola esté llena y no duerme. El consumidor de `abismo` sí manda; ahora
ayuda a inflar y casi nunca duerme. `diag.esperas` total por página (base → rama, todos los
hilos, retraso 0): `gigapixel` 4 416 → 1 351, `malla` 1 975 → 210, `abismo` 8 012 → 6 527 (el
resto de `abismo` es de Hilos 2c).

## 2. Tiempos (mínimo, ms; `uptime` entre 6 y 28)

Con retraso (`slow-wake`, base `teseo_m109_slow`, 9 turnos alternos):

| Sesión | Retraso | Base | Rama | Rama / su 0 |
|---|---|---|---|---|
| `gigapixel` | 0 | 1 376 | 1 326 | |
| | 2 ms | 1 459 | 1 465 | 1,10 |
| | 5 ms | 1 467 | 1 409 | 1,06 |
| `malla` | 0 | 188 | 175 | |
| | 2 ms | 215 | 197 | 1,13 |
| | 5 ms | 242 | 246 | **1,41** |

**La base no reproduce hoy el 4× de `gigapixel` que midió `despertar1.md`** (1 467 ms con 5 ms
frente a 1 376 sin retraso): con la máquina cargada nadie espera con núcleos libres. Lo que sí
se ve es la caída de esperas. `malla` con 5 ms no llega a 1,25.

Por qué: con 5 ms, cada llamada de `inflate_chunks_bounded` pasa de 50 a ~70 ms. Con
`TESEO_THREADS=10` y temporizadores en `run_pipeline`, los hilos del pool empiezan 6 ms tarde
(`despertar_us` 6 000) y el que lanza la región espera otros ~6 ms al cerrarla (`Wait` en
`sys::threads::scoped` duerme en `done` y el emulador alarga ese despertar). Es latencia del
pool, no de la tubería. Con `std::thread::scope` en vez del pool (probado y descartado)
`malla` con 5 ms da 218 ms (1,21) y `gigapixel` no cambia. **Hilos 2a (hilos del pool que
giran antes de dormir) debería cerrar esos ~25 ms; no se ha podido comprobar aquí.**

Sin retraso, todos los hilos y `TESEO_THREADS=N` (base → rama, mínimo):

| Sesión | Hilos | Base | Rama |
|---|---|---|---|
| `gigapixel` | todos | 1 376 (cpu 8,98) | 1 326 (9,01) |
| | 1 | 5 234 | 5 170 |
| | 2 | 2 861 | 2 794 |
| | 4 | 2 187 (2 604 en otra tanda) | 2 203 (2 747) |
| | 20 | 1 385 | 1 420 |
| `malla` | todos | 188 | 175 |
| | 1 / 2 / 4 / 20 | 788 / 579 / 341 / 221 | 792 / 585 / 342 / 209 |
| `abismo` | todos | 385 | 380 |
| `ovillo` | todos | 62 | 61 |
| `infinito` p1 (30 turnos) | todos | 6 | 5 |

Instrucciones retiradas (no dependen de la carga): `gigapixel` 121,12 → 121,37 G (+0,2 %),
`malla` 13,13 → 13,17 G, `abismo` 30,43 → 30,67 G, `infinito` 6,162 → 6,164 G, `ovillo`
4,690 → 4,696 G. El giro de 40 µs es el aumento.

Memoria máxima (arena de `review.sh`, `rss` MB): `gigapixel` 223,9 → 224,9 (tope 255),
`malla` 99,3 → 105,8 (tope 115).

## Qué falta

- `malla` con 5 ms (1,41): depende del pool (Hilos 2a); además hay ~35 ms de las otras
  regiones de la página fuera de mi terreno.
- La mitad de la cola de `malla` cubre ~6 ms, no 10: con 26 MiB cubriría 10 ms pero la
  memoria sube a ~130 MB (tope 115).
- Sin comprobar: máquina quieta (la carga impidió reproducir el 4× de la base).

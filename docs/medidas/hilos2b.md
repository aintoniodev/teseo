# Hilos 2b: las tuberías de inflado no deben depender de lo que tarda un hilo en despertar

> **Sin fusionar.** La rama `feat/hilos-2b2` (`ee12d9e`) quita las esperas de las tuberías de inflado (4 714 → 0 en el gigapixel), pero no gana tiempo: gigapixel +4,5 % de mediana y +4,4 % de CPU, malla +9,6 % de CPU. Se guarda la nota por lo medido: quién duerme, por qué, y cuánto cuesta girar y ceder. El diagnóstico de los despertares que sí está en `main` se cuenta en `despertar1.md`.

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

**La base reproduce el 4× de `gigapixel` solo a veces: el fallo es biestable.** La misma base con
5 ms tarda 1,35 s o 5,2 s según la tanda: o los hilos siguen en marcha o se forma un convoy
(todos duermen en cada trozo y despiertan a la vez). El mínimo de varios turnos esconde el
convoy y la arena mide una sola vez, por eso el mínimo no lo veía; la aceptación con retraso
es por mediana y máximo. (Con 40 µs de giro la rama tampoco lo arreglaba: 4 302 y 3 590 ms.) `malla` con 5 ms no llega a 1,25.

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


# Hilos 2b2: que las tuberías de inflado casi nunca duerman

Rama `feat/hilos-2b2`, sobre `feat/hilos-2b`. Máquina con carga de 13 a 48 todo el rato.

## Qué cambia

- **Espera en tres fases** (`src/handoff.rs`, el `Signal` adaptativo de Hilos 2c, copiado):
  girar 50 µs, ceder el turno (`yield_now`) hasta un presupuesto de 3 ms (`WAIT_BUDGET`, un
  trozo de `gigapixel` se infla en ~3,5 ms) y solo entonces dormir. El presupuesto sube a
  dos veces lo que cuesta despertar, medido en el proceso, con tope de 20 ms; si despertar
  cuesta menos de 400 µs no se gira más que el presupuesto.
- **Sin margen de media cola**: `sleepers_have_work` avisa en cuanto cabe un trozo. Con
  margen, `gigapixel` con 5 ms daba 36 esperas; sin él, 1 (misma máquina, 8 turnos).
- **Malla otra vez a 12 MiB**: con 16 la memoria máxima salía entre 112 y 125 MB (tope 115);
  con 12, 105-115 y las mismas esperas.
- **Hilos propios de la llamada** en `run_pipeline` en vez de los del pool: en la malla el pool
  cuesta ~13 % de tiempo con la máquina cargada (290 contra 251 ms de mediana) y con 5 ms
  de retraso 312 contra 263 ms. Es latencia del pool (Hilos 2a); cuando gire antes de dormir
  puede volver `pool::run_workers`.
- Probado y descartado: reserva por decodificación aprendida del tamaño real de los trozos
  (los trozos de `gigapixel` ocupan de media 4,8 MiB, el doble de su salida porque quedan en
  `u16`, y la reserva de 8,6 MiB es ya casi justa). Bajarla no quitaba esperas (la espera
  sobrante es de quien sobra, no de la reserva) y subía la memoria hasta 259 MB. También
  trozos menores (`TX_DIV` 14-33): más cortes bajo el cerrojo, sin menos esperas.

## Por qué dormían

El tope aprieta siempre: 10 trozos en curso reservan 86 MiB de los 96 MiB, y la media de trozos
guardados es de unos 10 con 4,8 MiB, así que cualquier retraso de la cadena llena la cola. No
hay hueco de diseño que lo arregle sin subir la memoria; lo que cambia es que quien sobra
espere cediendo el turno en vez de dormir. Con tope de 1 GB las esperas de `gigapixel` también
caen (911 → 76), lo que confirma la causa.

## Esperas por sitio (veces · ms dormidos, sumados, una página, instrumento temporal)

Base instrumentada (`a5d0981`) contra la rama con el mismo contador (el instrumento no está
en el commit):

| Sesión, retraso | Sitio | Base | Rama |
|---|---|---|---|
| `gigapixel`, 0 | tope | 4 050 · 3 855 / 3 949 · 3 256 / 4 686 · 5 150 | 0 / 0 / 172 · 1 175 |
| | sin plan, otro | 81 · 36, 103 · 90 | 0 / 0 / 0, 2 · 7 |
| `gigapixel`, 5 ms | tope | 1 008 · 7 407 / 810 · 5 785 / 930 · 7 286 | 5 · 45 / 9 · 96 / 0 |
| | sin plan, otro | 12 · 63, 24 · 198 | 0 |
| `malla`, 0 | tope | 792 · 373 / 1 332 · 376 / 772 · 434 | 0 |
| | sin plan | 126 · 33 | 0 |
| `malla`, 5 ms | tope | 90 · 520 | 0 |
| | sin plan | 15 · 78 | 0 |
| `abismo`, 0 (en orden) | tope / consumidor | 700 · 469 / 504 · 157 | 23 · 97 / 0 |
| `abismo`, 5 ms | tope | 1 190 · 8 573 | 307 · 3 531 |

El resto de las esperas de `abismo` (4 000 con 5 ms) no son de esta tubería (Hilos 2c).

## Esperas por página (mediana de `diag.esperas`) y tiempos (ms; mínimo/mediana/máximo)

Con retraso (`slow-wake`), base `teseo_m109_slow` contra `f2_slow`, turnos alternos con los
retrasos entrelazados; `uptime` 13-17:

| Sesión | Retraso | Base | Rama |
|---|---|---|---|
| `gigapixel` (9 turnos) | 0 | 1154/1346/1932, 4 714 esp. | 1123/1406/1984, 0 esp. |
| | 2 ms | 1168/1495/1906, 1 249 | 1124/1641/2114, 0 |
| | 5 ms | 1190/1557/2458, 741 | 1110/1500/2107, 0 |
| `malla` (15 turnos) | 0 | 172/191/268, 1 983 | 175/191/291, 3 |
| | 2 ms | 194/217/299, 199 | 182/202/285, 3 |
| | 5 ms | 229/246/322, 109 | 201/229/292, 3 |

`gigapixel` rama: mediana con retraso / sin retraso 1,17 (2 ms) y 1,07 (5 ms); máximo / mediana
sin retraso 1,50 (2 ms) y 1,50 (5 ms). `malla` 5 ms / 0: 1,20. Memoria máxima: `gigapixel` 244-249,
`malla` 106-109.

Con la máquina a carga 30-45 las medianas sin retraso de la rama y de la base se mueven hasta
un 50 % de una tanda a otra (`gigapixel` entre 1,3 y 4,1 s); estos números son de la tanda más
tranquila. Con la rama anterior de `feat/hilos-2b` (40 µs) y la carga de entonces, `gigapixel`
con 5 ms daba 4 302 y 3 590 ms y 1 019-1 425 esperas.

CPU e instrucciones sin retraso (base → rama): `gigapixel` 9,10 → 9,50 s de CPU y 121,2 → 126,0 G
(el giro y la cesión); `malla` 1,25 → 1,37 s y 13,24 → 13,35 G; `abismo` 30,50 → 30,87 G.

`TESEO_THREADS=20` y `40`, `gigapixel`, esperas (carga 30): 422 y 1 920 sin la espera nueva,
78 y 420 con ella (1 y 1 con el margen quitado); tiempo medio 1 660 y 1 965 ms (base 1 385
con 20 en otro momento: no comparable, no medí la base alternada).

## Qué falta

- Sin máquina quieta no se puede dar el «+3 % sin retraso»: `malla` 191 contra 191 y `gigapixel`
  1 406 contra 1 346 (+4,5 %) en la tanda más tranquila; el CPU de `gigapixel` sube un 4,4 % y el
  de `malla` un 9,6 % (tope 10 %).
- Tiempos de `TESEO_THREADS=20`/`40` con la base alternada, no medidos.
- `abismo` con 5 ms sigue en 3,1 s por esperas ajenas a esta tubería (Hilos 2c).

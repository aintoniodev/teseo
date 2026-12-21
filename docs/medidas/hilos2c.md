# Hilos 2c: la tubería del contenido no depende de lo que tarda en despertar un hilo

Medido en una máquina con carga de 17-37 (otros agentes): se fía solo de los
mínimos en turnos alternos y de las instrucciones retiradas. Base: `main` más
el PR 109 (`teseo_m109`, y `teseo_m109_slow` con `--features slow-wake`).

## Qué había

La arena midió `abismo` en 3,34 s con 0,77 núcleos. Aquí tarda 0,25-0,30 s. Con
`TESEO_WAKE_DELAY_US=5000` se reproduce (3,1 s): cada paso entre etapas
(productor, intérpretes, consumidor en orden, hilos de bandas) duerme en un
`Condvar` y vuelve milisegundos después, y el reparto en orden de `push_all`
frena a todos por el más lento (bloqueo en cabeza de línea).

## Qué duerme y por qué (antes, base instrumentada, sin retraso)

| sesión | sitio | veces | dormido | quien duerme |
|---|---|---|---|---|
| abismo | productor, cola llena | 738 | 295 ms | sobra (podría interpretar) |
| abismo | intérpretes, ventana `max_ahead` | 2171 | 975 ms | sobra |
| abismo | intérpretes, cola vacía | 1767 | 378 ms | espera al inflado |
| abismo | consumidor en orden | 209 | 62 ms | manda |
| abismo | inflado en orden (`chain.rs`, 2b) | 833 | 680 ms | manda (suelo) |
| abismo | lector del inflado (`ordered.rs`) | 644 | 198 ms | manda |
| abismo | hilo principal, `push_all` | 167 | 161 ms | manda |
| abismo | hilos de bandas sin chunk | 2699 | 1462 ms | sobra |
| cebolla | intérpretes, ventana | 792 | 148 ms | sobra |
| cebolla | intérpretes, cola vacía | 93 | 57 ms | arranque |
| ovillo | intérpretes, cola vacía | 382 | 238 ms | arranque |
| ovillo | consumidor | 34 | 30 ms | manda |

En `abismo` manda el productor (inflar, 114-155 ms de CPU en el camino
crítico) y el consumidor en orden; interpretar (~680 ms de CPU) y dibujar
(~540 ms) van repartidos y sobran hilos. Las esperas de `cebolla` y `ovillo`
son: todos los intérpretes dormidos esperando el primer bloque (4-9 ms
reales con retraso), el hilo principal esperando resultados en orden, la
ventana `max_ahead` (cebolla) y, al final de la página, la espera del pool
(`sys.rs`, `Wait::drop`: el principal espera a la última tarea), que es de
Hilos 2a.

## Después

| sesión | sitio | veces | dormido |
|---|---|---|---|
| abismo | productor | 61 | 88 ms |
| abismo | intérpretes | 1694 | 908 ms |
| abismo | consumidor | 226 | 109 ms |
| abismo | inflado en orden (2b) | 866 | 683 ms |
| abismo | lector del inflado (2b) | 747 | 237 ms |
| abismo | hilos de bandas | 1834 | 943 ms |
| cebolla | consumidor | 1 | 1,0 ms |
| cebolla | pool, fin de página (2a) | 1 | 3,3 ms |
| ovillo | consumidor | 1 | 2,9 ms |
| ovillo | pool, fin de página (2a) | 2 | 1,9 ms |

Con 5 ms de retraso, `abismo` queda en unas decenas de esperas en la
tubería; lo que sigue durmiendo es el inflado en orden (2b: 345-485 esperas,
2,2-3,5 s sumadas), fuera de este terreno.

## Qué se hizo

- `content/parallel/handoff.rs`: `Signal`, un `Condvar` que gira antes de
  dormir lo que cuesta despertar (aprendido en el propio proceso, media móvil,
  2 ms hasta medirlo, tope 20 ms; con despertares de menos de 400 µs no gira
  nada). Gira 50 µs sin ceder y después cede el núcleo (`yield_now`).
  Tolerante al envenenamiento. Los `Ordering` están justificados en el código.
- `Pipeline` (`content/parallel/stream.rs`) con tres señales (trabajo, sitio,
  resultados). Cuando la cola está llena, el productor gira 30 µs y, si nadie
  avisa, interpreta él mismo un bloque (`help`) en vez de dormir: nadie duerme
  habiendo trabajo.
- Márgenes: al productor se le despierta con la cola a la mitad (la mitad
  son ≥ 1,5 MB, muchos ms de consumo) y las bandejas de bandas avisan cuando
  les queda la mitad, no a cada bloque.
- Guardas `AbortOnPanic`: un pánico en cualquier etapa aborta la tubería y
  sale como antes, sin hilos colgados.
- Pruebas nuevas: cola con márgenes, productor que interpreta, aborto a
  mitad, pánico en intérprete y en productor, bandejas y `Signal`.
- Error encontrado al medir: `spin_wait` daba por no recibido un aviso
  llegado justo al acabar el giro y el productor se dormía sin que nadie le
  volviera a avisar (colgaba ~1 de cada 12-35 ejecuciones de `abismo` con
  5 ms). Corregido (se mira la cuenta ya con el cerrojo) y con prueba; 0 cuelgues
  en 100 ejecuciones con 5000 y 2000 µs después.

## Punto 4: hilos del pool

No se pasó a `pool::scoped`: crear los 11 hilos de una página cuesta
0,1-0,17 ms (medido con un programa suelto), y el pool, bajo `slow-wake`,
tarda en despertar a sus hilos como cualquier otro (2a). Las esperas entre
tareas que giran ya cubren el caso.

## Cifras (mínimos en turnos alternos, 9 por lado, 15 en sesiones cortas)

| sesión | retraso | base | ahora |
|---|---|---|---|
| abismo | 0 | 962 ms | 992 ms (en otro run: 392 / 397 ms; ruido) |
| abismo | 2000 µs | 1283 ms | 459 ms |
| abismo | 5000 µs | 3141 ms | 900 ms |
| cebolla | 0 | 261 ms | 225 ms |
| cebolla | 2000 µs | 312 ms | 247 ms |
| cebolla | 5000 µs | 271 ms | 237 ms |
| ovillo | 0 | 80 ms | 76 ms |
| ovillo | 2000 µs | 71 ms | 84 ms |
| ovillo | 5000 µs | 110 ms | 80 ms |
| gigapixel / malla / infinito | 0 | 1660 / 188 / 6,9 | 1631 / 184 / 6,4 |

Con la máquina así de cargada los absolutos valen poco; en el resto del
`review.sh` (turnos alternos, 1 hilo de cola): abismo 0,331 → 0,345 s,
cebolla 0,145 → 0,144, ovillo 0,0611 → 0,0608, malla 0,194 → 0,199, gigapixel
1,406 → 1,393, infinito 6,4 → 6,4 ms.

Instrucciones retiradas: abismo 30,55 → 30,83 G (+1 %), cebolla 14,98 →
15,13 G (+1 %), ovillo 4,71 → 4,74 G. Memoria máxima: abismo 183 → 174 MB
(el máximo de la meta es 180), cebolla 59 → 60 MB (65), ovillo 122 → 126 MB
(125: pasa por 1 MB, el base ya estaba 4 MB por encima de los 118 de la meta;
en `review.sh` da 117 frente a 116).

## Lo que no llega y qué haría después

- `abismo` con 5 ms: 900 ms frente a un tope de 1,25× lo que dura sin retraso.
  `stream_bench` mide 317 ms sin retraso y 893 con 5 ms, de los que el inflado
  suma 757 ms frente a 114: descontado, 250 ms ≤ 396 (cumple). El tiempo que
  falta lo duerme el inflado en orden (2b).
- `cebolla` y `ovillo` con 5 ms no bajan de 1,15× por un residuo de 9-16 ms:
  la espera del hilo principal en `Wait::drop` de una región del pool al
  acabar la página (`sys.rs`, 2a). Lo siguiente es girar ahí, o repartir la
  última tarea para que la ejecute el hilo que espera.
- El arranque (todos los intérpretes esperando el primer bloque) cuesta
  un despertar entero; se podría arrancar el productor antes de lanzar los
  intérpretes.

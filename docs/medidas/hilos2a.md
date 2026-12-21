# Hilos 2a: la primera región de una página no espera a que despierte nadie

Base: `6ec7083` (`main` + PR 109). Máquina: M5 (4+6 núcleos), **carga de 8 a 37
durante todas las medidas** (otros agentes): los mínimos valen, las medianas no.

## Qué hace

- Un hilo del pool que acaba una tarea, o acaba de nacer, gira (`spin_loop`)
  hasta 3 ms antes de dormir en su `Condvar`. Un solo contador de plazo
  (`ROUSED_NS`) permite alargarlo desde fuera sin ninguna llamada al sistema.
- Repartir una tarea a un hilo que gira es un cerrojo sin disputa y un
  `AtomicBool` (`pending`); solo se llama a `notify_one` si el hilo duerme.
  Se reparte primero a los que giran.
- `pool::rouse()` / `teseo::rouse()`: despierta a los dormidos para que giren y
  alarga el plazo de los que ya giran. Se llama al final de `warm_up`, tras
  `Document::open` y al empezar cada página.
- Quien lanza la región gira antes de esperar a los rezagados (`Wait`), y la
  puerta de datos de `hatch` (`Gate`) gira antes de dormir: sin esto `guiones`
  seguía pagando 5 ms por la espera de la puerta.
- Cupo: nunca giran más hilos que núcleos. Y si el sistema expulsa a hilos que
  giran (tres huecos de más de 200 µs en 10 ms) el giro se apaga 200 ms: con
  10 procesos ajenos compitiendo, girar solo quita el núcleo a quien trabaja.

## Presupuesto de giro: 3 ms

Con 0,3 ms la primera región de `oraculo` ya encuentra los hilos dormidos
(7,8 ms con retraso de 5 ms); con 1 ms, `babel` p1 (2,97 ms contra 1,5); con
2-3 ms ambos bien. Se fija en 3 ms: como mucho 9 hilos × 3 ms = 27 ms de CPU.

## Cifras (mínimos)

Retraso de 5 ms (`slow-wake`), sin retraso → con retraso, misma rama, carga
7-9 en la mejor tanda:

| Sesión | Sin retraso | Con 5 ms |
|---|---|---|
| `oraculo` | 3,38 | 3,5-7,3 (según carga) |
| `fractal` | 5,40 | 5,48 |
| `guiones` | 1,22 | 1,13 |
| `babel` p1 / p2 | 1,60 / 8,04 | 1,58 / 9,30 |
| `firmamento` | 37,1 | 38,5 |

Antes (base): `oraculo` 15,2 ms, `infinito` p1 23,6 ms, `guiones` 6,1 ms con
5 ms. Con carga de 15 o más el giro se apaga por el detector y se pierde la
mejora, a propósito (ver más abajo): `infinito` p1 con 5 ms midió 11,0 contra 6,9
sin retraso con carga 15.

## Lo que no se cumple del todo

- Con carga ≥ 12 (otros agentes) o con 10 procesos `perl` compitiendo, o bien
  se mantiene el giro y las medianas empeoran un 20-100 %, o bien el detector
  lo apaga y no hay mejora con retraso. Se eligió lo segundo.
- Con 10 `perl`, mínimos iguales en 5 de 6 sesiones pero `fractal` +25 % y
  las medianas/p90 peores: el detector necesita unos ms para actuar.
- `infinito` con 5 ms: mejor que la base (23,6 → 11-12 ms) pero no ≤ 1,15 veces
  con carga alta. Su `abrir` dura 125 ms; el `rouse` tras abrir da menos de lo
  que tarda un despertar lento hasta la primera región. Siguiente paso: lanzar
  la primera región antes de resolver el árbol de páginas, o despertar a mitad
  de `Document::open`.

# Páginas pequeñas 1: dónde se va el tiempo de `guiones` y `babel` p1

Máquina: M5 (4 núcleos de rendimiento y 6 de eficiencia), cargada por otros agentes
(`uptime` entre 4,6 y 10,9 durante las medidas). Base: `main` 6773e16. Esta rama
**no cambia código**: no encontré un recorte del coste fijo que se pudiera medir
con esa carga, y las metas no se alcanzan. Aquí están las cifras y lo que haría.

## El suelo (lo que cuesta una página sin dibujo)

Binario de la arena, mínimos de `pagina` en ms, 1000 × 1000 px:

| Página | todos los hilos | `TESEO_THREADS=1` |
| --- | --- | --- |
| en blanco (sin contenido) | 0,11 | 0,16 |
| un solo rectángulo 400 × 400 (camino general) | 0,51 | 2,16 |

`abrir` queda en 0,08-0,11 ms en todas. El coste fijo de verdad (lienzo,
hilos, tablas) está **fuera** de `pagina` desde las vueltas anteriores
(ADR 0010: `warm_up` toca el lienzo y crea los hilos antes del reloj). Dentro
queda reservar el `Vec` de salida (~0,02 ms, ya paginado) y el reparto.
`small_pages_bench` (procesos nuevos) da, con todos los hilos, para el
coste fijo suelto: lienzo 3 MB 0,17 ms, hilos del pool 0,08 ms, escribir 3 MB 0,37 ms
(esto último va fuera de `pagina`). Un proceso vacío ejecuta 32 M de
instrucciones (arranque más `warm_up`); `guiones` 105 M y `babel` 87 M.

Conclusión: **el coste fijo es ~0,1-0,2 ms de `pagina`**, el 10-20 % de
`guiones` y el 10 % de `babel`. No explica la distancia a la meta.
(Aparte: un solo rectángulo por el camino general cuesta 2,2 ms con un hilo,
13 ns por píxel de relleno opaco; no es de estas sesiones, pero es el único
sitio donde el lienzo `f32` RGBA de 16 MB sí pesa.)

## Desglose de `pagina` (mínimos, ms, con la máquina cargada)

Con `small_pages_bench` (procesos nuevos) y trazas temporales en el binario:

| | `guiones` | `babel` p1 |
| --- | --- | --- |
| tomar la página y la vista | 0,01 | 0,00 |
| escena (`build_scene`) | 0,40 | 0,65 (precarga de patrones 0,36 + intérprete 0,20) |
| reconocer | 0,08 + 0,03 de tablas | 0,32 (`nest::recognize`) |
| dibujar | 0,55 (10 hilos, repartidos a 80-144 filas cada uno) | 0,65 |
| total medido | 1,0-1,4 | 1,3-1,7 |
| 1 hilo: dibujar en caliente | 2,8 | 2,1 |

- `guiones`: los 10 hilos acaban a la vez (0,73-0,77 ms desde que arranca el
  reconocimiento) y despiertan a tiempo: no hay cola ni arranque tardío. El
  dibujo está limitado por **cálculo**: 60 instrucciones por píxel en caliente
  (compone ~40 %, `fill_family` ~28 %, `place_columns` ~18 %); la composición
  ya sale vectorizada (`fmul.4s`, `ld3`/`st3`). La escena son ~6 M de
  instrucciones de 67 M por fotograma en caliente.
- `babel`: el dibujo son las integraciones de `nest/` (no tocadas aquí).
  La escena y `nest::recognize` son 1 ms en serie antes de dibujar; el recorrido
  de los 83 patrones (resolver objetos) son ~0,3 ms de la precarga.
- Fallos de página: 800-870 «page reclaims» frente a 650 del proceso vacío
  (~0,1 ms como mucho).

## Probado y descartado

- Pasar la precarga de patrones de `std::thread::scope` (hilos nuevos) a los
  hilos del pool: mínimo `prefetch` 0,372 → 0,356 ms y `pagina` igual; dentro
  del ruido. No se conserva.
- Esperar en la puerta de `hatch` girando 300 µs en vez de dormir: sin cambio
  (el reparto ya empieza a la vez).

## Por qué no llega a la meta

`guiones` ≤ 0,6 ms pide quitar ~0,4 ms de 1,0: escena 0,25-0,4 + dibujo 0,55 en
serie con el reconocimiento. Con la máquina cargada las diferencias por debajo de
~0,1 ms no se pueden separar del ruido con mínimos de turnos alternos, y lo que
queda de coste fijo es menor que eso.

## Qué haría después

1. `guiones`: reconocer la trama **en flujo** sobre los bytes de contenido
   (como `shrink::stream`), sin construir la escena de 999 trazos (ahorra
   ~0,25-0,4 ms) y sin interponer el intérprete general.
2. `guiones`: bajar de 60 a ~30 instrucciones por píxel. Las fronteras de las
   dos familias inclinadas caen cada ~3 px, así que `fill_family` y
   `place_columns` pagan una frontera por cada tres píxeles y por fila.
   Componer las dos familias fusionando sus fronteras evitaría escribir y
   releer las celdas; `place_columns` podría ir en `f32` con el entero aparte.
3. `babel`: precarga de patrones sin resolver cada objeto por separado
   (0,3 ms en serie) y `nest::recognize` en paralelo con el intérprete; es
   trabajo en `nest/` y en `content/`, que otro encargo toca a la vez.

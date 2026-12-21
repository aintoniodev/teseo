# Hilos 3b: una sola espera, calibrada al arrancar

Base: `feat/hilos-3` (9b5a244). Máquina: M5 (4+6 núcleos) con **carga de 10 a 48**
mientras se medía (otros agentes): los tiempos sueltos valen poco, los
instrucciones retiradas sí.

## Qué cambia

- `sys::threads` guarda un solo dato: lo que cuesta despertar un hilo
  (`wake_cost`), que fija `calibrate_wake` al arrancar y afinan los despertares
  reales (`learn_wake`, media móvil). Antes de saberlo vale cero.
- `warm_up` calibra antes de crear el pool: duerme un hilo 2 ms, lo despierta 7
  veces con `threads::wait` (así `slow-wake` lo alarga igual) y toma la mediana.
  Tope: 60 ms, también si el hilo no vuelve.
- Presupuesto de giro (pool, `spin_wait` de la puerta y `Signal`): cero si
  despertar cuesta menos de 400 µs; si no, el doble del coste, con tope de
  20 ms. Con cero, `rouse` y `rouse_and_wait` no hacen nada.
- `Signal` vive en `src/handoff.rs` y usa ese dato. `diag` lleva
  `despertar_medido_us`.

## Lo medido

Coste calibrado sin retraso, 30 arranques de `guiones` (carga 13): mínimo 5 µs,
mediana 7 µs, máximo 201 µs. Con `slow-wake`: 2000 µs → 2510 µs y 5000 µs →
6260 µs (la espera con plazo del sistema suma de 0,5 a 1,3 ms).

¿Depende de cuánto lleva dormido el hilo? Aquí no: dormido 0,3 / 3 / 30 ms,
mediana de 9 despertares, carga 23: 3-4 / 3-5 / 6-8 µs. Dormirlo 2 ms basta.

Sin retraso, instrucciones retiradas (mínimo de 9-25 turnos alternos contra
`main`+109): entre −0,0 % y +0,4 % salvo `babel` p1 (+0,9 %, 4 M de instrucciones
en total) y `enigma` (−3,8 %). El mínimo, no la mediana: con carga 30 la misma
base va de 9,5 a 15 G en `enigma` por los giros del sistema.

Con retraso la mejora contra la base es clara (`abismo` 3 100 → 800-900 ms con
5 ms; `babel` p2 36 → 10-24 ms), pero **con carga ≥ 15 el detector de
expulsiones de 2a apaga el giro** y la mediana pasa de 1,15 veces (con carga
10 sí: `babel` p2 1,11, `oraculo` 1,06, `infinito` p982335 1,18). No lo he
tocado: con la máquina vacía no he podido comprobar el criterio.

# Malla 6: refinar y componer en la GPU

Página de `malla` (2 mallas de 3000×3000 vértices, 36 M de triángulos) a 1000 px.
Máquina muy cargada por otros agentes (carga 30-37 durante las medidas): solo
los mínimos y las instrucciones retiradas son fiables.

## Qué hay

El código no se fusionó (gana un 6 % y gasta 55 MB más); está en la rama `feat/malla-6c`, commit 1bb942d.

`src/render/fast/mesh/gpu.rs` y `kernels.metal`: la GPU lee el almacén compacto
tal cual, guarda por muestra (12 por píxel, patrón R2) el mayor índice de
triángulo con un máximo atómico (resultado independiente del orden) y un segundo
núcleo evalúa el programa de color y promedia. Se usa con mallas de al menos
2 M de triángulos, hilos > 1 y `TESEO_GPU` distinto de `0`. Cualquier fallo
(o `FORCE_FAILURE` en `cfg(test)`) devuelve `None` y dibuja la CPU.

## Cifras (mínimo de 9 turnos alternos, `pagina`, todos los hilos)

| | main (`teseo_m98`) | GPU | `TESEO_GPU=0` |
|---|---|---|---|
| `pagina` | 146,8 ms | 137,5 ms | 147,0 ms |
| instrucciones retiradas | 13,21 G | 4,31 G | 13,13 G |
| memoria máxima | 106 MB | 161 MB | 106 MB |

Con `TESEO_THREADS=1` la GPU no se usa: igual que `main` (12,6 G instrucciones).

Fases (`mesh_bench`, 8 repeticiones, mínimo): montar 77 ms (inflar, igual en
los dos), CPU: visibilidad 20,5 + refinado 28,5 + composición 16,7 = 66 ms;
GPU: transformar/subir 2,8 + visibilidad 39,3 + composición 14,4 = 57 ms.

Exactitud (`sesgo`, lado 1000, 16 muestras × 4 semillas, páginas `out` y
`out836`): con GPU |dif| media 0,259, p99 6,5, error propio rms 1,40; con
`TESEO_GPU=0` media 0,260, p99 6,0, rms 1,65. Dentro de media ≤ 1 y p99 ≤ 8.

## Qué limita y por qué no se llega a la meta

Inflar (77 ms con 10 hilos) es un suelo fijo por encima de la meta de 18,7 ms
y también de los 70 ms en frío: la GPU solo puede recortar los ~60 ms de después.
Hoy no se solapan, porque la GPU necesita las matrices de la página y el inflado
ocurre al montar la escena. La GPU ahorra el 67 % de las instrucciones de CPU
pero el reloj solo baja ~6 %.

## Qué haría después

1. Solapar: lanzar el pase de visibilidad por losas según se inflan (el máximo
   atómico no depende del orden), con la matriz resuelta antes de inflar.
   Total esperado ≈ inflado + composición ≈ 90 ms.
2. Dos flujos Huffman intercalados por hilo al inflar: parecía lo único que baja el suelo; probado sin ganancia en `flate_doble.md`.
3. `refine_cell` con NEON no se probó: la GPU lo sustituye.

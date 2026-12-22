# Fractal 16: la hoja testigo y los rivales

Leídos el 22-12-2026 `galgo`, `PDFinitivo` y `BoquitaPDF` (MIT): solo lectura, sin compilar ni ejecutar. De ellos no se
conocen instrucciones ni tiempos propios; lo de abajo sale de su código.

## Qué hace cada uno

| | Galgo | PDFinitivo | BoquitaPDF | Teseo (antes) |
|---|---|---|---|---|
| Niveles de la recursión | en textura los de 64 px o menos; los mayores, directos | textura por grupo aislado y tamaño (pasos de 2^¼), nunca mayor que la página | textura por Form y tamaño (cubos de 64 a 768 px) | textura por nivel; el superior se funde en la página |
| Lado de la textura | potencia de dos, ≥ 2 por píxel y ≥ 8 en el lado corto | 1,25 por píxel | ≥ 1,05 por píxel, mínimo 64 | 3 por píxel, mínimo 32 |
| Lectura | 4 bilineales por píxel, en un nivel reducido | una por píxel | bilineal en coma fija | una o 2 × 2 bilineales |
| Hoja pequeña | se dibuja una vez en su textura | una vez por textura que la contiene | una vez, a 64 px o más | una vez: 32 × 32 texeles, 16 muestras |
| Hoja grande (testigo) | directa, a su tamaño | directa, a su tamaño | directa, a su tamaño | directa, a su tamaño |
| Sombreado Tipo 4 | compilado, por lotes | por lotes de 4096 puntos, **1 por píxel** | compilado, 1 por píxel | compilado, por lotes, **100 por píxel** |

## La diferencia de CPU

El testigo mide 0,3 de la página: unos 300 × 300 px, con la roseta dentro. Su función es un seno suave que cambia más de
0,05 dentro de un píxel, y esa era la condición para tomar 10 × 10 muestras: unos 7 millones de evaluaciones frente a
unas 70 000. Con un hilo, sin LTO, en `outn5`/`outn6` (992/1008 px):

| Muestras por lado | CPU de la página (ms) | Diferencia con la respuesta |
|---|---|---|
| 10 | 338 / 352 | 1,0029 / 1,0379 |
| 4 | 224 / 216 | 1,0031 / 1,0385 |
| 2 | 211 / 201 | 1,0046 / 1,0414 |
| 1 | 200 / 193 | 1,0105 / 1,0540 |

Ahora deciden la curvatura y el rango de las sondas (`shade_probe.rs`): suave (curvatura ≤ 1/32 y rango ≤ 0,5; en
`outn6` llegan a 0,028 y 0,47), 2 × 2; con saltos o bordes de dominio,
10 × 10.

Reparto de la CPU antes (perfil con un hilo): sombreado Tipo 4 46 %, trazo y cobertura 23 %, pirámide 23 %. Con 4 × 4:
34 %, 24 % y 19 %.

## Lo que queda

- Trazo de la roseta grande: `atan2` en el aplanado y en las uniones redondas.
- Sombreado: `ChunkBuf::new_zero` reserva memoria en cada lote (un 6 % del total).
- Fidelidad: con 2 × 2 muestras de página y texturas a 4 por píxel la diferencia queda en 0,82/0,79, con un 55 % más de
  CPU. No se activa. Las potencias de dos y el mínimo de 64 no mejoran de forma consistente (0,98–1,63).

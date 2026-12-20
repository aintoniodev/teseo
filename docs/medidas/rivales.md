# Rivales en el Mac de desarrollo

Equipo: Apple M5, 10 núcleos, 16 GB. El de la arena es un M1 Pro de 32 GB.

## Pasada final (20 de diciembre de 2026)

Teseo de `main` 4eb1104. PDFs de la semilla 860008013 (`out/`; `firmamento`, `enigma` y `cebolla` no estaban y se generaron con `generar.py` y esa semilla). Lado 1000 px, proceso nuevo por toma. El tiempo es el que ordena la web de la arena: el paso `pagina`, sin `abrir`.

- **Arena**: el lector más rápido que la arena acepta en `medir/resultados.jsonl` (`ultimos` y `valor_paso` de `arena.py`, con `veredictos.json`). Son tomas del 19 y 20 de diciembre en el M1 Pro, con la semilla 836952754.
- **Aquí**: ese mismo lector, si estaba compilado, en turnos alternos con Teseo. **Los binarios locales son del 17 de diciembre, más viejos que los de la arena**: kret-pdf-engine no es `arena-5f0974a` y Quijote es la versión 1, no la 2. Su columna no dice cuánto tarda aquí la versión publicada.
- **Teseo**: mínimo de 7 tomas o más. La carga media fue de 1,6 a 5 en las alternas hasta `oraculo`, de 5 a 18 en `firmamento` y de 17 a 21 en `enigma`, `guiones`, `ovillo`, `cebolla` y la segunda tanda, por otros agentes.
- **Factor**: tiempo del rival entre tiempo de Teseo. El de la arena compara máquinas distintas, y el M5 es más rápido que el M1 Pro: favorece a Teseo.

La meta es 10× frente al mejor rival aceptado (ADR 0006 y 0008). **No** marca las sesiones que no llegan, según el factor de la arena.

| Prueba | Mejor rival aceptado | Arena (M1 Pro) | Aquí | Teseo aquí | Factor arena | Factor aquí | ¿10×? |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `fractal` | kret-pdf-engine | 18,5 ms | 11,0 ms | 5,13 ms | 3,6 | 2,1 | **No** |
| `gigapixel` | Quijote | 1,64 s | 2,24 s | 0,913 s | 1,8 | 2,5 | **No** |
| `abismo` | Galgo | 370 ms | | 213 ms | 1,7 | | **No** |
| `malla` | kret-pdf-engine | 187 ms | 194 ms | 147 ms | 1,3 | 1,3 | **No** |
| `infinito`, página 1 | Quijote | 12,6 ms | 27,7 ms | 4,58 ms | 2,7 | 6,0 | **No** |
| `infinito`, página 982.335 | Quijote | 108 ms | 164 ms | 4,99 ms | 21,6 | 32,9 | Sí |
| `infinito`, página 999.999 | Quijote | 103 ms | 160 ms | 4,58 ms | 22,4 | 34,9 | Sí |
| `babel` | Quijote | 2,73 ms | 1,91 ms | 1,35 ms | 2,0 | 1,4 | **No** |
| `babel`, zoom × 10^20 | BoquitaPDF | 9,88 ms | | 7,62 ms | 1,3 | | **No** |
| `oraculo` | Quijote | 50,3 ms | 57,7 ms | 3,42 ms | 14,7 | 16,9 | Sí |
| `firmamento` | kret-pdf-engine | 144 ms | 61,7 s | 55,2 ms | 2,6 | 1.117 (binario viejo) | **No** |
| `enigma` | BoquitaPDF | 0,796 s | | 1,04 s | **0,77** | | **No** |
| `guiones` | Quijote | 1,60 ms | 1,23 ms | 1,05 ms | 1,5 | 1,1 | **No** |
| `ovillo` | Galgo | 256 ms | | 38,0 ms | 6,8 | | **No** |
| `cebolla` | Centollo PDF | 679 ms | | 99,3 ms | 6,8 | | **No** |

Llegan 3 de 15. En `enigma` BoquitaPDF publica menos tiempo que Teseo, aunque en una máquina más lenta. Galgo, BoquitaPDF y Centollo PDF no están compilados aquí.

El factor de aquí sale de las tomas alternas; en `guiones` Teseo dio en ellas 1,09 ms.

### Contando `abrir`

La web da `abrir` en columna aparte. Solo cambia el resultado en `infinito`, donde Teseo tarda unos 56 ms en abrir. Con `abrir` + `pagina`:

| Prueba | Arena | Aquí (Quijote 1) | Teseo aquí | Factor arena | Factor aquí |
| --- | --- | --- | --- | --- | --- |
| `infinito`, página 1 | 29,6 ms | 85,0 ms | 60,8 ms | 0,5 | 1,4 |
| `infinito`, página 982.335 | 126 ms | 221 ms | 61,2 ms | 2,1 | 3,6 |
| `infinito`, página 999.999 | 121 ms | 217 ms | 61,1 ms | 2,0 | 3,6 |

Así, ninguna de las tres llega a 10×.

### Contrastes

- **Instrucciones retiradas** (`/usr/bin/time -l`, proceso entero, incluye `abrir`), rival local entre Teseo: `fractal` 1,2; `gigapixel` 1,4; `malla` 1,2; `infinito` 0,21 (página 1) y 1,9 (hondas); `babel` 1,1; `oraculo` 17; `firmamento` 1.140; `guiones` 1,0.
- **Semilla de la arena**: Teseo con los PDFs de la semilla 836952754 (`out836/`) da tiempos parecidos, salvo `abismo` (271 ms frente a 217 en la misma tanda) y `ovillo` (46,6 ms frente a 38,0).

## Ejes nuevos de la arena

Medidos el 20 de diciembre con sus arneses y el mismo binario.

| Eje | Arnés | Teseo |
| --- | --- | --- |
| Conformidad | `conformidad.py` | 33/33 |
| Estabilidad | `estabilidad.py` | 18/18, y fuzzing 150/150 |
| Interactividad | `interactividad.py`, 3 pasadas, carga 12-16 | 0,98-0,99: scroll 2-3 ms, salto 3 ms, zoom 16 ms, gigante 204-238 ms |

## Los rivales frente a nuestra tolerancia

Diferencia sobre 255 con el modo exacto de Teseo (64 muestras, media de dos semillas). En `gigapixel`, `babel`, `guiones`, `oraculo` y `ovillo`, con las referencias de la arena: la sección siguiente dice cuánto se alejan de la verdad. Nuestra tolerancia es media ≤ 1 y p99 ≤ 8.

| Prueba | kret-pdf-engine | Quijote |
| --- | --- | --- |
| `gigapixel` | 0,07 / 1 | 0,07 / 1 |
| `babel` | 0,05 / 0 | 0 / 0 |
| `babel`, zoom | 0,07 / 0 | 0 / 0 |
| `guiones` | 0,00 / 0 | 0,00 / 0 |
| `oraculo` | 0,04 / 0 | 0,02 / 0 |
| `ovillo` | 0,61 / 6 | 0,61 / 6 |
| `malla` | 0,73 / 22 | 2,06 / 22,5 |
| `infinito`, página 1 | 2,64 / 22,5 | 3,36 / 28 |
| `infinito`, página 982.335 | 3,17 / 25 | 3,76 / 29 |
| `infinito`, página 999.999 | 2,98 / 29 | 2,89 / 28,5 |
| `abismo` | 7,50 / 34,5 | 3,61 / 15,5 |

- En `infinito` la diferencia está en el detalle fino del fractal. Con un filtro de caja de 4 píxeles baja a 1,1 de media: los dos rivales reparten bien la tinta, pero no dibujan el detalle de cada píxel.
- En `abismo` los dos salen más claros, en todos los canales y en toda la página: +4,5 kret-pdf-engine, +2 Quijote. Es el error de *conflation* al componer una tras otra las coberturas de figuras que se tocan. El modo exacto a 64 muestras tiene aquí un ruido propio de 3,6 de media entre semillas, así que la cifra de Quijote está en el límite de lo que se puede medir.
- `fractal` a 1000 px, frente al dibujo estricto de Teseo: kret-pdf-engine 3,58 / 13 y Quijote 2,11 / 8. Entre ellos, los dos rivales difieren 3,3 de media (p99 11).
- En `fractal` e `infinito` Teseo aproxima como la arena acepta, sin alejarse más que el rival más fiel (ADR 0009).

## Error real, sin el ruido de la referencia

El modo exacto tiene ruido propio, y las referencias de la arena son también aproximaciones. Para separar las dos cosas, el error real de una imagen r se estima con dos pasadas exactas de semillas independientes, x e y: rms = √media((r−x)(r−y)). El ruido de x y el de y no se correlacionan, así que se cancela. Es el «error propio rms» de `sesgo`.

| Prueba | Teseo | kret-pdf-engine | Quijote | Referencia de la arena |
| --- | --- | --- | --- | --- |
| `babel` | 3,95 (rama de mosaicos) | 4,01 | 3,95 | 3,95 |
| `babel`, zoom | 3,81 (rama de mosaicos) | 4,15 | 3,81 | 3,81 |
| `ovillo` | 3,59 | 13,2 | 13,2 | 13,3 |
| `guiones` | 0 | 2,04 | 2,04 | 2,04 |
| `malla` | 1,66 | 4,79 | 5,29 | |
| `abismo` | 4,03 | 10,65 | 5,81 | |
| `infinito`, página 1 | 2,37 | 9,0 | 9,6 | |
| `infinito`, página 982.335 | 2,53 | 10,0 | 10,7 | |
| `infinito`, página 999.999 | 2,09 | 9,4 | 9,7 | |

- `babel`: la referencia de la arena toma 4×4 puntos por píxel y el color medio de las casillas menores de 0,6 celdas. Quijote la copia byte a byte y kret-pdf-engine casi. En los bordes de las casillas del tamaño de un píxel falta el área cubierta: Teseo a 4000 px, reducido 4× por caja, queda a 0,54 del modo exacto. El modo exacto tiene razón, y coincidir con la referencia no basta.
- `ovillo`: la referencia, kret-pdf-engine y Quijote salen 5,6 más claros en toda la envolvente, porque estiman el solapamiento con un modelo estadístico (`1-exp(-área)`). Teseo dibuja la geometría real: sesgo −0,09.
- `guiones`: nadie tiene sesgo; la diferencia está en el detalle de cada píxel.
- El camino rápido de Teseo en `abismo` sale 2,2 más claro que el modo exacto: la misma *conflation* que los rivales, en menor grado. Está en arreglo.

## Qué significa «correcto» para la arena

La arena juzga a ojo. La norma permite pintar entero cualquier píxel que una figura toque, y la arena acepta los dibujos aproximados de los rivales nuevos. Teseo no usa esa regla: pinta la cobertura real con la tolerancia del ADR 0003.

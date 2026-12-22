# Finura del aplanado de curvas

`FLATTEN_TOLERANCE` pasa de 0,02 a 0,08 px (y la del trazo, que es la cuarta parte, de 0,005 a 0,02).
Medido el 22-12-2026 sobre `68aa038`, LTO en los tres, con la máquina cargada: valen las
instrucciones, no los tiempos. Pergamino, páginas 100 a 115 seguidas, con abrir y escribir incluidos.

| Corpus | Finura | Instrucciones | Ciclos | Frente a 0,02 (media / p99 / máx.) | Frente a `--exact` (media / p99 / p99,9) |
|---|---|---|---|---|---|
| outn5 (992) | 0,02 | 1043 M | 415 M | – | 0,024 / 1 / 3 |
| | 0,04 | 921 M | 395 M | 0,009 / 1 / 6 | 0,030 / 1 / 4 |
| | 0,08 | 834 M | 356 M | 0,026 / 1 / 14 | 0,045 / 2 / 6 |
| outn6 (1008) | 0,02 | 1061 M | 445 M | – | 0,024 / 1 / 3 |
| | 0,04 | 944 M | 401 M | 0,009 / 1 / 5 | 0,030 / 1 / 4 |
| | 0,08 | 865 M | 384 M | 0,028 / 1 / 15 | 0,046 / 2 / 6 |

Con 0,08, el fractal baja un 6-7 % de instrucciones (media 0,004, máx. 6) y el abismo entre 0 y 1 %
(media 0,04, p99 2, máx. 14). Cebolla, guiones, babel, malla, firmamento y oráculo no cambian ni un byte.

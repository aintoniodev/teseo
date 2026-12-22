# Inflado 8: más de un literal por consulta

> **Sin fusionar.** La rama `feat/flate-8` (`e9f15af`) quedó neutral y su código no entró en `main`. Se guarda la nota por el perfil y por lo que se probó y no sirve.

**Objetivos no alcanzados** (gigapixel −25 % de instrucciones y `pagina` ≤ 0,85 s;
malla `montar` ≤ 60 ms). La premisa del encargo no se cumple en gigapixel.

## Dónde se va el tiempo (perfil medido)

Símbolos por pasada de gigapixel (byte a byte, 1 hilo): ~77 M literales sueltos y
**ninguna pareja seguida**; ~1149 M copias cortas (longitud < 8), 115 M copias
largas. Unos 4,8 bytes y 16 bits por símbolo. No hay dos literales en 12 bits,
así que una tabla con parejas no puede ayudar.

- 1 hilo: ~85 G instrucciones, el 91 % en `decode_fast`, ~57 instrucciones por
  símbolo, IPC 4,5–5.
- 10 hilos: ~112 G instrucciones, IPC ≈ 4,1. Casi todo se decodifica en modo
  marcadores (`u16`): `decode_marker_combined` 45–55 %, `resolve_adler` ~17 %,
  `build_combined` 5–6 %, `build_table` ~2 %. Los marcadores persisten porque los
  literales son el 1,2 % de los bytes y la ventana tarda ~2,7 MB en limpiarse,
  más que el trozo.
- malla: 6635 bloques, todos por el camino de literales (tabla de 11 bits, códigos
  de 6–8 bits): tampoco caben dos literales en 12 bits.

## Qué se probó

| Prueba | Resultado |
|---|---|
| Parejas de literales en la tabla combinada (`has_pairs`, solo si >50 % de huecos son literales) | Neutral: gigapixel 112,7 vs 113,2 G (10 h), 85,7 vs 85,8 G (1 h); ciclos iguales. Sin la puerta costaba +2,5 % |
| Dos símbolos por recarga en `decode_fast` y marcadores | −2/−4 % de instrucciones pero IPC 5,06 → 4,3/3,7: `pagina` ~10 % peor. Descartado |
| Cuatro literales por consulta en el bucle de literales | malla 13,149 → 13,096 G (−0,4 %), sin efecto en tiempo. Descartado |

Las parejas casi nunca se usan en producción (la tabla combinada solo se elige
cuando dominan las copias), así que `has_pairs` queda como código de bajo riesgo
cubierto por `difftests` pero sin ganancia medida.

## Qué haría después

- El coste está en el modo `u16` y en `resolve` (≈ +27 G sobre 1 hilo): hace falta
  limpiar antes la ventana (propagar la ventana conocida del trozo anterior, o
  trozos que empiecen en un bloque con ventana corta). Eso vive en `chain.rs`,
  fuera de este terreno.
- Entrelazar dos flujos exige tocar `chain.rs`. (Probado después en un banco: no gana, `flate_doble.md`.)
- Aligerar `build_combined`/`build_table` (~8 % de las instrucciones) reutilizando
  tablas entre bloques con las mismas longitudes de código.

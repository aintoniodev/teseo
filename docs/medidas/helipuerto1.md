# Helipuerto 1: trazos sueltos pintados mientras se inflan

`singularidad_helipuerto.pdf` (semilla 551203977): 21,9 millones de trazos
`x y m x y l S` de largo cero en 689 MB de contenido (108 MB comprimidos).
La escena entera no hace falta: cada trazo con extremo redondo es un disco
opaco, y la unión de discos del mismo color es un «o» de bits.

## Ruta (`src/render/fast/dots/`)

- El contenido se infla en paralelo (`inflate_chunks_bounded`) y cada hilo
  lee su trozo nada más inflarlo. Los trozos se cortan después de un `S`; las
  medias frases se unen en orden.
- El estado gráfico se aplica en el orden del contenido y convierte cada
  racha de trazos en un encargo de pintado.
- Cada color seguido es una capa de máscaras de 8×8 muestras por píxel
  (teselas de 64×64 bajo demanda). Al componer, cada muestra es de la última
  capa que la cubre.
- Solo se prueba con 32 MB o más de contenido comprimido, sin grupo de página,
  y si los primeros 64 KiB ya son de trazos sueltos.

## Cuándo renuncia (la página sigue por el camino general)

- Cualquier operador fuera de estos: `q Q cm w J j M i d` (solo guiones
  vacíos) `ri`, colores `g rg k cs sc scn G RG K CS SC SCN` de dispositivo,
  `m l h re W W* n S`, `BMC BDC EMC` sin diccionario en línea. Entre ellos,
  renuncia con `gs`, rellenos, texto, imágenes, formularios, sombreados,
  comentarios y cadenas.
- Matriz que no sea una semejanza; recorte que no sea un rectángulo recto.
- Uniones: subtrazados de más de un segmento, o cerrados con largo.
- Trazo con largo y extremo cuadrado o plano, o de más de 32 píxeles.
- Medio grosor menor de 0,71 muestras (un disco así puede no tocar ningún
  centro) o mayor de 8 píxeles. En el helipuerto es 0,96 muestras a 1000 px:
  **por debajo de unos 750 px de lado renuncia** y la página cuesta lo de
  antes.
- Topes: 64 capas, 8192 teselas, 16 MB de texto y 16 384 rachas u operadores
  por trozo, 128 MB leídos fuera de turno sin que el turno avance en 10 s.

## Cifras (página 1 a 1000 px, 10 núcleos)

| | Antes (cifras de la arena) | Ruta |
|---|---|---|
| Página | 9 s | 0,62 a 0,65 s (carga 46 a 124) |
| CPU | 54 s | 2,1 s |
| Memoria máxima | 4,3 GB | 192 a 223 MB |
| Diferencia media con la referencia | 0,14 | 0,0071 (máx. 17; 207 píxeles > 8) |
| Instrucciones | | 30,7 G |

Con `TESEO_THREADS=1` la imagen es byte a byte la misma (4,5 s de página con
la máquina cargada). La referencia es `ref_helipuerto(semilla=551203977)`,
12×12 muestras por píxel.

No se ha medido la meta de menos de 0,5 s en una máquina sin carga.

El abismo sale byte a byte igual que con `main`, y en el mismo perfil de
compilación gasta las mismas instrucciones con la ruta y sin ella (41,0 a 41,2 G).

# La GPU también para malla y gigapixel

`malla` y `gigapixel` no llegan a 10× con la CPU, que ya va casi entera (unos 9 de 10 núcleos). En `malla` la CPU se reparte entre inflar Flate y refinar y componer triángulos de Gouraud; en `gigapixel`, en inflar 2,9 GB de Flate y reducir la imagen. Como en `enigma` (ADR 0012), Teseo puede usar la GPU con Metal, cargado con `dlopen` solo cuando la escena lo pide, con el `unsafe` en `src/sys.rs` y sin crates.

## Reglas

- Cada página se reconoce por la forma de la escena, nunca por el archivo (ADR 0002).
- `malla`: la GPU puede refinar y componer los triángulos. Su resultado cumple la tolerancia estricta frente al modo exacto (ADR 0003), igual que el de la CPU, y es el mismo en cada ejecución. Como la coma flotante de la GPU no tiene por qué dar los mismos bits, la imagen con GPU y sin ella puede diferir dentro de esa tolerancia.
- `gigapixel`: inflar en la GPU es una prueba, sin garantía de que gane. Los bytes inflados son idénticos a los de la CPU y la imagen, la misma byte a byte.
- Sin GPU, con `TESEO_GPU=0`, con `TESEO_THREADS=1` o si Metal falla a mitad, todo va por la CPU con un dibujo correcto.

## Resultado de la prueba de `gigapixel`

Inflar en la GPU **no gana** (cifras en `docs/medidas/gigagpu1.md`). Un hilo por bloque Deflate, sin ventana y con marcas, da bytes idénticos a los de la CPU pero rinde unos 2 GB/s de salida (la CPU entera, 6,5 GB/s) y el 93 % de la salida son marcas que hay que guardar en `u16`. Hacen falta 10,7 GB/s para 0,6 s y 39 GB/s para 164 ms. `gigapixel` sigue en la CPU y no hay camino con GPU en `src/`. La sonda (`examples/gpu_inflate_probe.rs` y el envoltorio `sys::metal::Compute`) no se fusionó: está en la rama `feat/gigagpu-1`, commit 19fa2d3.

## Resultado de `malla`

La GPU dibuja `malla` (cifras en `docs/medidas/malla6.md`): 137,5 ms frente a 146,8 ms, con un 67 % menos de instrucciones de CPU (4,3 G frente a 13,2 G) y 161 MB de memoria frente a 106 MB. Cumple la tolerancia estricta con y sin GPU. No llega a 10×: inflar (77 ms) es el suelo y no se solapa con la GPU. Siguiente paso: dibujar por losas mientras se infla. Por un 6 % y 55 MB más de memoria, el camino con GPU no se fusionó: está en la rama `feat/malla-6c`, commit 1bb942d.

## Opciones descartadas

- Solo CPU. Las ideas que quedan (dos flujos Huffman intercalados por hilo, NEON en el refinado) se estiman en un 30 %, lejos de 10×. (Los flujos intercalados se probaron después en un banco y no ganan: `docs/medidas/flate_doble.md`.)

## Consecuencias

- El frío de compilar el kernel (ADR 0012) cuenta en estas sesiones, que la arena mide una sola vez.
- El tiempo de estas páginas depende de lo ocupada que esté la GPU.

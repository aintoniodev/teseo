# La GPU también para malla y gigapixel

`malla` y `gigapixel` no llegan a 10× con la CPU, que ya va casi entera (unos 9 de 10 núcleos). En `malla` la CPU se reparte entre inflar Flate y refinar y componer triángulos de Gouraud; en `gigapixel`, en inflar 2,9 GB de Flate y reducir la imagen. Como en `enigma` (ADR 0012), Teseo puede usar la GPU con Metal, cargado con `dlopen` solo cuando la escena lo pide, con el `unsafe` en `src/sys.rs` y sin crates.

## Reglas

- Cada página se reconoce por la forma de la escena, nunca por el archivo (ADR 0002).
- `malla`: la GPU puede refinar y componer los triángulos. Su resultado cumple la tolerancia estricta frente al modo exacto (ADR 0003), igual que el de la CPU, y es el mismo en cada ejecución. Como la coma flotante de la GPU no tiene por qué dar los mismos bits, la imagen con GPU y sin ella puede diferir dentro de esa tolerancia.
- `gigapixel`: inflar en la GPU es una prueba, sin garantía de que gane. Los bytes inflados son idénticos a los de la CPU y la imagen, la misma byte a byte.
- Sin GPU, con `TESEO_GPU=0`, con `TESEO_THREADS=1` o si Metal falla a mitad, todo va por la CPU con un dibujo correcto.

## Opciones descartadas

- Solo CPU. Las ideas que quedan (dos flujos Huffman intercalados por hilo, NEON en el refinado) se estiman en un 30 %, lejos de 10×.

## Consecuencias

- El frío de compilar el kernel (ADR 0012) cuenta en estas sesiones, que la arena mide una sola vez.
- El tiempo de estas páginas depende de lo ocupada que esté la GPU.

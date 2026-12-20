# El visor usa crates, en un crate aparte

Teseo tendrá un visor con ventana para macOS, Linux y Windows: abrir un PDF, desplazarse entre páginas, zoom, ir a una página y buscar texto. Escribir a mano una ventana para cada sistema no aporta velocidad a lo que mide la arena, así que el visor usa crates para la ventana, la entrada y el volcado de píxeles.

El visor vive en un crate propio del mismo repositorio, `teseo-visor`, que depende de `teseo` por ruta. Tiene su propio workspace y su `Cargo.lock`, y el workspace raíz lo excluye: si fuera miembro, Cargo pediría el índice de sus crates incluso para `cargo build -p teseo`. El paquete `teseo` sigue sin dependencias (ADR 0001): lo que compila la arena, `cargo install … --bin teseo teseo`, no descarga ni compila ningún crate ajeno. Todo lo que el visor dibuja sale del motor de Teseo; los crates solo ponen la ventana y los eventos.

## Opciones descartadas

- Ventana nativa de macOS sin crates, por el runtime de Objective-C desde `src/sys.rs`. Cumple el ADR 0001, pero solo sirve en macOS.
- Visor web con el motor en WebAssembly. Sin ventana nativa y con otro modelo de hilos.
- Crates en el paquete `teseo`, tras una *feature*. El `Cargo.lock` y el árbol de dependencias del paquete que compila la arena dejarían de estar vacíos.

## Consecuencias

- La búsqueda pide que el motor extraiga texto con su posición (`ToUnicode`, codificaciones, anchos), que hoy no hace. Esa parte va en `teseo`, sin crates.
- Hay que comprobar en cada cambio del visor que `cargo build -p teseo` funciona sin red y con un `CARGO_HOME` vacío.
- El visor se compila y se prueba desde `visor/` (o con `--manifest-path visor/Cargo.toml`): `cargo test` en la raíz no lo cubre.
- El `unsafe` de los crates del visor queda fuera del ADR 0004, que rige solo el paquete `teseo`.

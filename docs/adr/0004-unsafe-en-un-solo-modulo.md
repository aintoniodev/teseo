# `unsafe` en un solo módulo

`unsafe` está prohibido en todo el código salvo en un módulo pequeño que contiene `mmap` y las instrucciones NEON. Cada bloque lleva escrito qué debe garantizar quien lo llama, y los campos que sostienen un invariante son privados.

Se apoya en `/bookai-rust`: el código cliente es seguro cuando el `unsafe` queda encerrado en bibliotecas que cumplen sus condiciones (RustBelt, `rb-safe-code-plus-verified-unsafe-libraries-is-safe`).

## Consecuencias

- El módulo pasa Miri con Stacked Borrows y con Tree Borrows.
- Miri no ejecuta llamadas a C (`miri-cannot-execute-ffi`), así que `mmap` se cubre con sanitizers y pruebas propias.
- Cada rutina NEON tiene una versión sin NEON que da el mismo resultado.

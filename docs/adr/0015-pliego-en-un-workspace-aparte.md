# 0015. Pliego, el restaurador de escaneos, en un workspace aparte

## Contexto

Pliego restaura páginas escaneadas: las endereza, corrige la perspectiva de una foto, suaviza sombras e iguala márgenes entre páginas. Reproduce papero-engine (MIT, © 2026 Josh Puckett, commit 1092297) y lo amplía con lo que ese motor deja fuera: leer el PDF y escribir otro. No es una prueba de pdf-arena ni la arena lo mide.

## Decisión

Vive en `pliego/`, un workspace propio excluido del de la raíz, con tres paquetes: `pliego-motor` (el port, sin dependencias, ni siquiera Teseo), `pliego-es` (entrada y salida; usa Teseo como lector de PDF y decodificador JPEG) y el binario `pliego`. El paquete `teseo` no cambia: ningún archivo de `src/`, ninguna dependencia, ninguna feature. De la raíz solo se tocan la lista `exclude` de `Cargo.toml` y `.gitignore`.

La versión fiel del motor (`Settings::faithful()`) se coteja con el original ejecutado en Node (`pliego/motor/oraculo/`); las mejoras son ajustes aparte para que la fiel siga siendo comprobable.

## Opciones descartadas

- **Un módulo dentro de `teseo`:** entraría en el binario que compila la arena y abriría la puerta a tocar el camino medido.
- **Compilar el original a un navegador:** Teseo no tiene salida web (ADR 0013) y el original ya lo hace.
- **Usar crates de imagen y de PDF:** el codificador JPEG y el escritor de PDF son pequeños, y sin ellos `pliego/Cargo.lock` solo lista paquetes del repositorio.

## Consecuencias

- `cargo build`, `cargo test` y `cargo install --bin teseo` desde la raíz no ven Pliego; hay que entrar en `pliego/` o pasar `--manifest-path pliego/Cargo.toml`. La CI de la raíz no lo cubre.
- Pliego depende de la API pública de Teseo (`document`, `pages`, `view`, `content`, `render`, `scene`, `jpeg`, `image`); un cambio en esos tipos puede romperlo sin que lo avise la CI.
- Las medidas y las limitaciones están en `pliego/motor/NOTAS.md`.

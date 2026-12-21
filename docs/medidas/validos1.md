# Válidos 1: un PDF válido no da error por un trazo o un operador corriente

## Hecho

- **Ancho cero** (ISO 32000-1, 8.4.3.2): un píxel de dispositivo en cualquier dirección, con guiones en espacio de usuario.
- **Guiones de longitud cero** con extremo redondo (círculo) o cuadrado (orientado por la tangente).
- **Operador desconocido:** se descartan sus operandos y se sigue. En un trozo especulativo se renuncia y se rehace en serie, porque el trozo puede haber empezado a media cadena. Fuera de `BX`/`EX`, el dibujo en flujo cede al camino general.
- **XObject PostScript o de subtipo desconocido:** no se pinta.
- **`/Interpolate`:** se rechazaba toda imagen ampliada con la marca. Es una sugerencia (8.9.5.3): ahora se dibuja sin interpolar.
- **Fallo de cobertura que ya estaba en `main`:** con más de 64 aristas en una fila, un borde justo tras la última columna se descartaba y la fila salía en blanco. Pasaba, por ejemplo, con `[5 5] 0 d 1 w` sobre una línea alineada con la rejilla.

Las pruebas están en `src/render/fast/validos_tests.rs`.

## Pendiente

- El inventario de los `Error::Unsupported` de `src/` no se ha hecho.
- Sin medidas de tiempo ni de instrucciones.

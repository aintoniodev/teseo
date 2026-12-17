# Teseo

Teseo es un lector de PDF que compite en pdf-arena. Este glosario fija las palabras con las que hablamos de la competición y del dibujo. Entre paréntesis, el nombre en el código.

## La competición

**Arena**:
El concurso pdf-arena: su generador, su arnés de medición y sus tablas.
_Evita_: benchmark, torneo

**Monstruo** (`monster`):
Cada uno de los nueve PDFs válidos que escribe la arena para poner al límite a un lector.
_Evita_: caso, fichero de prueba

**Prueba** (`trial`):
Un monstruo y una página concreta, medidos en un proceso nuevo. Hay doce: la primera página de cada monstruo, dos páginas lejanas de `infinito` y el zoom de `babel`.
_Evita_: sesión, test

**Semilla** (`seed`):
El número que cambia cómo está escrito un monstruo sin cambiar su dibujo ni su dificultad.

**Ronda** (`round`):
Una medición completa de las doce pruebas con monstruos escritos con una misma semilla.

**Rival** (`rival`):
Cualquier otro lector medido en la arena.
_Evita_: competidor, motor

## Velocidad

**Camino general** (`general path`):
La forma de dibujar que vale para cualquier PDF admitido, sin suponer nada sobre él.

**Aceleración** (`acceleration`):
Un algoritmo más rápido que se activa por una propiedad del significado del PDF y da el mismo dibujo que el camino general, dentro de la tolerancia.
_Evita_: atajo, caso especial, fast path

**Atajo** (`shortcut`):
Un algoritmo que se activa por cómo está escrito el archivo. Está prohibido en Teseo.
_Evita_: aceleración, optimización

## Corrección

**Cobertura** (`coverage`):
La parte del área de un píxel que ocupa una figura, de 0 a 1.
_Evita_: antialiasing, suavizado

**Referencia** (`reference`):
La imagen que se toma como correcta para una prueba. Sale del modo exacto o del cálculo de la arena, nunca de un rival.
_Evita_: golden, imagen esperada

**Modo exacto** (`exact mode`):
El dibujo de Teseo sin aceleraciones ni aproximaciones, tan lento como haga falta. Produce referencias.

**Tolerancia** (`tolerance`):
La diferencia máxima admitida entre un dibujo y su referencia.

**Escena** (`scene`):
La página ya entendida y todavía sin dibujar. Es lo que reciben los dos dibujantes.
_Evita_: display list, árbol de dibujo

**Nodo** (`node`):
Un formulario, una celda de patrón o una máscara dentro de la escena. Se guarda una vez aunque se use muchas.

**Serie** (`glyph run`):
Un `Tj`, `TJ`, `'` o `"` ya convertido en glifos con una matriz y una pintura comunes. Cada glifo guarda su identificador y su posición horizontal desde el origen de la serie.

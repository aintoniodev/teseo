# El rival correcto es el que acepta la arena

Han aparecido rivales nuevos, kret-pdf-engine y Quijote, mucho más rápidos que los anteriores. La arena los da por buenos en las doce pruebas. Con nuestra tolerancia (ADR 0003) solo pasan en seis: `gigapixel`, `babel` (las dos páginas), `guiones`, `oraculo` y `ovillo`.

La meta de 10× (ADR 0006) se mide frente al rival más rápido que la arena acepta, aunque sea aproximado. Es lo que se ve en la tabla pública.

Teseo mantiene su tolerancia: media ≤ 1 y p99 ≤ 8 frente al modo exacto. Así seguimos siendo más correctos que todos y buscamos la velocidad con algoritmos nuevos, no con el error que los rivales se permiten.

Ya no hay pruebas sin rival correcto, así que desaparece la meta de 10 segundos para `fractal` y el zoom de `babel`.

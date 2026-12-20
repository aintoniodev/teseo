# `ovillo`, con la tolerancia de la arena

En `ovillo` el dibujo estricto (ADR 0003) no baja de unos 100 ms, y la arena acepta que sus rivales estimen el solapamiento de las agujas con un modelo de Poisson (ADR 0008). El usuario decidió que, como en `fractal` e `infinito` (ADR 0009), el modo rápido pueda aproximar así: cada aguja reparte su área en celdas de 2 px a lo largo de su eje y la cobertura es `1 − exp(−1,1·área)`.

La condición es no alejarse del dibujo estricto de Teseo más que el rival más fiel, Quijote, medido el 19 de diciembre de 2026: media ≤ 6,19, p99 ≤ 51, error propio rms ≤ 13,21 y sesgo por canal ≤ 6,18 / 6,18 / 4,48. Se activa por la estructura del relleno ya interpretado (un único relleno no nulo de al menos 4096 triángulos finos, del mismo sentido y con direcciones variadas), no por la prueba; lo demás sigue por el camino anterior, y el modo exacto no cambia.

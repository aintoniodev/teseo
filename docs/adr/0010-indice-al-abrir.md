# El índice de páginas se construye al abrir y el arranque va fuera del reloj

`abrir` deja listo el índice de todas las páginas, sacado del árbol real (una tabla, o el índice de cadena en los árboles largos), y así `pagina` no depende de lo honda que esté la pedida.
Antes de `abrir` solo se prepara lo que no depende del documento: los hilos del pool, que esperan dormidos, las tablas de la fuente incluida y la memoria de la imagen.
Antes del reloj no se lee el documento: leerlo o interpretarlo fuera del paso que lo mide sería trampa.

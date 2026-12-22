# Arquitectura

Este documento fija los tipos que comparten los módulos y quién es dueño de cada cosa. Una tarea puede cambiar lo que hay dentro de su módulo. Para cambiar un tipo compartido hace falta un PR aparte.

## El recorrido

```text
archivo ─ Source ─> Document ─> PageTree ─> PageInfo
                     │                        │
                     └──── content ───────────┴─> Scene ─> render ─> Image ─> PPM
                                                            ├ exact
                                                            └ fast
```

`Scene` es la frontera. Todo lo anterior entiende PDF y no sabe de píxeles. Todo lo posterior dibuja y no sabe de PDF. Los dos dibujantes leen la misma `Scene`, y por eso se pueden comparar.

## Módulos

| Módulo | Dueño de | No puede |
| --- | --- | --- |
| `sys` | `mmap`, NEON, la GPU (ADR 0012) y el pool de hilos. Es el único con `unsafe` (ADR 0004) | Saber nada de PDF |
| `source` | Los bytes inmutables del archivo, mapeados o en memoria, baratos de clonar | Copiar el archivo |
| `pool` | Los hilos, sobre `std::thread::scope` | Tener hilos vivos entre páginas |
| `geom` | `Point`, `Matrix`, `Rect`, en `f64` | |
| `flate` | Descomprimir, en serie y en paralelo | Conocer predictores: v1 da error |
| `syntax` | El léxico, los números y `Obj` | Leer del archivo por su cuenta |
| `document` | `xref`, *object streams* y la caché de objetos | Interpretar contenidos |
| `pages` | El árbol de páginas y la herencia | Recorrer el árbol con recursión: mide un millón de niveles |
| `function` | Las funciones de tipo 2 y 4 | |
| `shading` | Los sombreados 1, 3 y 5, ya leídos | Pintar |
| `font` | Los contornos de Liberation Sans y la tabla WinAnsi | |
| `content` | Pasar de operadores a `Scene` | Decidir cómo se dibuja |
| `scene` | Los tipos de la página ya entendida | Tener lógica de dibujo |
| `render::exact` | El modo exacto (ADR 0005) | Usar aceleraciones |
| `render::fast` | El camino general rápido y las aceleraciones | Mirar el texto del PDF (ADR 0002) |
| `image` | `Image` y la escritura de PPM | |

El paquete tiene dos ejecutables. `teseo` cumple el protocolo de los adaptadores de la arena. `teseo-verify` compara dos PPM y da la media, el p99 y el máximo de la diferencia.

## Tipos compartidos

```rust
pub struct ObjRef { pub num: u32, pub r#gen: u16 }

pub enum Obj {
	Null, Bool(bool), Int(i64), Real(f64),
	Str(Arc<[u8]>), Name(Arc<[u8]>),
	Array(Arc<[Obj]>), Dict(Arc<Dict>), Stream(Arc<Stream>), Ref(ObjRef),
}

/// Una página, con la herencia ya resuelta.
pub struct PageInfo {
	pub media_box: Rect, pub rotate: Rotate, pub user_unit: f64,
	pub resources: Arc<Dict>, pub contents: Vec<ObjRef>,
}

/// Un grafo sin ciclos. Cada formulario, celda de patrón o máscara es un nodo, y aparece una sola vez
/// aunque se use muchas.
pub struct Scene {
	pub root: NodeId,
	pub nodes: Vec<Node>, pub paths: PathStore, pub states: Vec<State>, pub clips: Vec<Clip>,
	pub shadings: Vec<Shading>, pub images: Vec<ImageSource>, pub strokes: Vec<StrokeStyle>,
	pub matrices: Vec<Matrix>, pub paints: Vec<Paint>, pub tilings: Vec<Tiling>,
	pub runs: Vec<GlyphRun>, pub glyphs: Vec<RunGlyph>,
}

pub struct Node { pub bbox: Option<Rect>, pub group: Option<Group>, pub ops: Vec<Op> }
pub struct Group { pub isolated: bool, pub knockout: bool }

/// Cada `MatrixId` apunta a la tabla de matrices; el índice 0 es la identidad.
/// Cada `Matrix` lleva de las coordenadas del objeto a las del nodo que lo contiene.
pub enum Op {
	Fill { path: PathId, to_node: MatrixId, rule: FillRule, paint: PaintId, state: StateId },
	Stroke { path: PathId, to_node: MatrixId, style: StrokeId, paint: PaintId, state: StateId },
	Shade { shading: ShadingId, to_node: MatrixId, state: StateId },
	Image { image: ImageId, to_node: MatrixId, state: StateId },
	Glyphs { run: RunId, state: StateId },
	Child { node: NodeId, to_node: MatrixId, state: StateId },
}

pub enum Paint {
	Rgb([f32; 3]),
	Tiling(TilingId),
}

pub struct Tiling {
	pub cell: NodeId, pub to_node: Matrix, pub bbox: Rect,
	pub x_step: f64, pub y_step: f64,
}

/// Una serie por cada `Tj`, `TJ`, `'` o `"`. `RunGlyph.x` está en unidades de em
/// del contorno, en el espacio de entrada de `to_node` y desde el origen de la serie.
pub struct GlyphRun { pub to_node: Matrix, pub paint: PaintId, pub glyphs: Range<u32> }
pub struct RunGlyph { pub glyph: GlyphId, pub x: f32 }

pub struct State {
	pub clip: Option<ClipId>, pub blend: Blend,
	pub fill_alpha: f32, pub stroke_alpha: f32,
	pub soft_mask: Option<SoftMask>,
}

/// Una pila de recortes: cada uno apunta al que había antes.
pub struct Clip { pub parent: Option<ClipId>, pub path: PathId, pub to_node: Matrix, pub rule: FillRule }
pub struct SoftMask { pub node: NodeId, pub to_node: Matrix }

pub fn render(scene: &Scene, view: &View, options: &Options) -> Result<Image, Error>;
```

`Source` es un `Arc` sobre `Mmap` o `Vec<u8>` con `Deref<Target = [u8]>`. `Document::source()` devuelve el `Source` del archivo. `Scene`, `ImageSource` e `ImageData` derivan solo `Clone`, porque `Source` no se compara ni se formatea.

```rust
pub enum ImageData {
	Rgb(Arc<[u8]>),
	Flate { source: Source, range: Range<usize> },
}

pub struct ImageSource {
	pub width: u32, pub height: u32, pub interpolate: bool, pub data: ImageData,
}
```

`ImageSource` siempre es RGB de 8 bits por canal. `render::render` reparte según `options.mode` entre `exact::render` y `fast::render`.

`View` lleva de la página a los píxeles e incluye `/Rotate`. El lado mayor mide los píxeles pedidos, con el mismo redondeo que `encajar` en el `comun.h` de la arena.

## Reglas que cruzan módulos

- **Nodos únicos.** `content` crea un nodo por cada par de objeto y recursos. Con esto, los 48,8 millones de rosetas de `fractal` son doce nodos en memoria.
- **Origen flotante.** Un punto baja de un nodo a otro multiplicando por la inversa de la matriz. Al buscar su celda en un patrón, solo se resta el desplazamiento si el índice de celda no es cero. Así un punto a 5e-18 del origen no pierde sus cifras.
- **Números en `f64`.** Las coordenadas usan `f64` en todo el recorrido. Los colores usan `f32`.
- **Sin recursión sobre datos del archivo** que puedan anidarse sin límite. `content` da error por encima de 256 niveles de formularios.
- **Errores con causa.** Lo que v1 no admite da `Error::Unsupported` con el nombre de la función del PDF. Nunca se dibuja a medias en silencio. La excepción son las anotaciones: la que no se sabe dibujar se salta entera y la página sale con el resto.
- **Memoria.** Un *stream* de más de 64 MB no se descomprime entero en memoria si quien lo usa puede leerlo por trozos.

## Orden de construcción

1. El esqueleto con estos tipos, los ejecutables, las pruebas y la integración continua.
2. En paralelo: lectura del archivo, Flate, funciones y sombreados, fuente, contenidos y modo exacto.
3. El camino general rápido.
4. En paralelo: un agente por monstruo, cada uno en su copia de trabajo.

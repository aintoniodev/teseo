//! Geometría en `f64`: puntos, rectángulos normalizados y matrices del PDF.

/// Un punto o vector en el plano.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

impl std::ops::Add for Point {
    type Output = Point;

    fn add(self, rhs: Point) -> Point {
        Point::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl std::ops::Sub for Point {
    type Output = Point;

    fn sub(self, rhs: Point) -> Point {
        Point::new(self.x - rhs.x, self.y - rhs.y)
    }
}

impl std::ops::Mul<f64> for Point {
    type Output = Point;

    fn mul(self, rhs: f64) -> Point {
        Point::new(self.x * rhs, self.y * rhs)
    }
}

/// Rectángulo alineado con los ejes. Sus campos se guardan siempre con
/// `x0 <= x1` e `y0 <= y1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Rect {
    /// Construye un rectángulo y ordena sus coordenadas.
    pub fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self {
            x0: x0.min(x1),
            y0: y0.min(y1),
            x1: x0.max(x1),
            y1: y0.max(y1),
        }
    }

    /// Rectángulo con las cuatro esquinas dadas en cualquier orden.
    pub fn from_points(a: Point, b: Point) -> Self {
        Self::new(a.x, a.y, b.x, b.y)
    }

    pub fn x0(&self) -> f64 {
        self.x0
    }

    pub fn y0(&self) -> f64 {
        self.y0
    }

    pub fn x1(&self) -> f64 {
        self.x1
    }

    pub fn y1(&self) -> f64 {
        self.y1
    }

    pub fn width(&self) -> f64 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> f64 {
        self.y1 - self.y0
    }

    /// Transforma las cuatro esquinas y devuelve su caja envolvente.
    pub fn transform_bbox(&self, m: &Matrix) -> Rect {
        let p0 = m.apply(Point::new(self.x0, self.y0));
        let p1 = m.apply(Point::new(self.x1, self.y0));
        let p2 = m.apply(Point::new(self.x1, self.y1));
        let p3 = m.apply(Point::new(self.x0, self.y1));
        let min_x = p0.x.min(p1.x).min(p2.x).min(p3.x);
        let min_y = p0.y.min(p1.y).min(p2.y).min(p3.y);
        let max_x = p0.x.max(p1.x).max(p2.x).max(p3.x);
        let max_y = p0.y.max(p1.y).max(p2.y).max(p3.y);
        Rect::new(min_x, min_y, max_x, max_y)
    }

    /// Intersección con otro rectángulo. Devuelve `None` si no se tocan.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1);
        let y1 = self.y1.min(other.y1);
        if x0 > x1 || y0 > y1 {
            None
        } else {
            Some(Rect { x0, y0, x1, y1 })
        }
    }

    /// Caja envolvente de los dos rectángulos.
    pub fn union(&self, other: &Rect) -> Rect {
        Rect {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    /// Indica si el punto cae dentro del rectángulo o en su borde.
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x0 && p.x <= self.x1 && p.y >= self.y0 && p.y <= self.y1
    }
}

/// Matriz afín del PDF con el convenio de vector fila: `[x y 1] * M`.
///
/// `x' = a*x + c*y + e` e `y' = b*x + d*y + f`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for Matrix {
    fn default() -> Self {
        Self::identity()
    }
}

impl Matrix {
    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self { a, b, c, d, e, f }
    }

    pub const fn identity() -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)
    }

    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    /// Aplica primero `self` y después `next`.
    ///
    /// Con vector fila el resultado es el producto `self * next`.
    ///
    /// ```
    /// use teseo::geom::{Matrix, Point};
    ///
    /// let translate = Matrix::translate(10.0, 0.0);
    /// let double = Matrix::scale(2.0, 1.0);
    /// let p = Point::new(1.0, 2.0);
    /// // Primero se suma 10 y luego se multiplica por 2.
    /// assert_eq!(translate.then(double).apply(p), Point::new(22.0, 2.0));
    /// // El orden contrario da otro resultado.
    /// assert_eq!(double.then(translate).apply(p), Point::new(12.0, 2.0));
    /// ```
    pub fn then(self, next: Matrix) -> Matrix {
        Matrix {
            a: self.a * next.a + self.b * next.c,
            b: self.a * next.b + self.b * next.d,
            c: self.c * next.a + self.d * next.c,
            d: self.c * next.b + self.d * next.d,
            e: self.e * next.a + self.f * next.c + next.e,
            f: self.e * next.b + self.f * next.d + next.f,
        }
    }

    /// Transforma un punto con la traslación incluida.
    pub fn apply(&self, p: Point) -> Point {
        Point::new(
            self.a * p.x + self.c * p.y + self.e,
            self.b * p.x + self.d * p.y + self.f,
        )
    }

    /// Transforma una dirección sin traslación.
    pub fn apply_vector(&self, p: Point) -> Point {
        Point::new(self.a * p.x + self.c * p.y, self.b * p.x + self.d * p.y)
    }

    /// Determinante `a*d - b*c`.
    pub fn determinant(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// Inversa de la matriz, si existe.
    ///
    /// Solo devuelve `None` cuando el determinante es exactamente cero o no es
    /// finito. No usa épsilon: una escala de `1e-40` o `1e20` se invierte.
    pub fn invert(&self) -> Option<Matrix> {
        let det = self.determinant();
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        Some(Matrix {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Matrix, Point, Rect};

    fn near(a: f64, b: f64) {
        assert!(
            (a - b).abs() <= 1e-9 * (1.0 + a.abs() + b.abs()),
            "{a} != {b}"
        );
    }

    #[test]
    fn rect_normalizes() {
        let r = Rect::new(10.0, 20.0, -5.0, 3.0);
        assert_eq!((r.x0(), r.y0(), r.x1(), r.y1()), (-5.0, 3.0, 10.0, 20.0));
        assert_eq!(r.width(), 15.0);
        assert_eq!(r.height(), 17.0);
    }

    #[test]
    fn rect_operations() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        let b = Rect::new(5.0, 5.0, 15.0, 8.0);
        assert_eq!(a.intersect(&b), Some(Rect::new(5.0, 5.0, 10.0, 8.0)));
        assert_eq!(a.intersect(&Rect::new(20.0, 0.0, 30.0, 10.0)), None);
        assert_eq!(a.union(&b), Rect::new(0.0, 0.0, 15.0, 10.0));
        assert!(a.contains(Point::new(0.0, 10.0)));
        assert!(!a.contains(Point::new(10.1, 5.0)));
    }

    #[test]
    fn rect_transform_bbox_rotates() {
        let r = Rect::new(0.0, 0.0, 10.0, 20.0);
        let m = Matrix::new(0.0, 1.0, -1.0, 0.0, 0.0, 0.0);
        assert_eq!(r.transform_bbox(&m), Rect::new(-20.0, 0.0, 0.0, 10.0));
    }

    #[test]
    fn matrix_applies_and_inverts() {
        let m = Matrix::new(2.0, 1.0, -3.0, 4.0, 5.0, -6.0);
        let p = Point::new(1.5, -2.0);
        let q = m.apply(p);
        assert_eq!(
            q,
            Point::new(2.0 * 1.5 - 3.0 * -2.0 + 5.0, 1.0 * 1.5 + 4.0 * -2.0 - 6.0)
        );
        let v = m.apply_vector(p);
        assert_eq!(v, Point::new(q.x - 5.0, q.y + 6.0));
        let inv = m.invert().expect("invertible");
        let back = inv.apply(q);
        near(back.x, p.x);
        near(back.y, p.y);
        let id = m.then(inv);
        near(id.a, 1.0);
        near(id.b, 0.0);
        near(id.c, 0.0);
        near(id.d, 1.0);
        near(id.e, 0.0);
        near(id.f, 0.0);
    }

    #[test]
    fn invert_without_epsilon() {
        for s in [1e-40, 1e20] {
            let m = Matrix::scale(s, s);
            let inv = m.invert().expect("escala válida");
            near(inv.a * s, 1.0);
            near(inv.d * s, 1.0);
        }
        assert!(Matrix::scale(0.0, 1.0).invert().is_none());
        let infinite = Matrix::new(f64::INFINITY, 0.0, 0.0, 1.0, 0.0, 0.0);
        assert!(infinite.invert().is_none());
        let nan = Matrix::new(f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0);
        assert!(nan.invert().is_none());
        let overflows = Matrix::new(1e308, 0.0, 0.0, 1e308, 0.0, 0.0);
        assert!(overflows.invert().is_none());
    }

    #[test]
    fn then_composes() {
        let a = Matrix::new(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);
        let b = Matrix::new(-1.0, 0.5, 2.0, 3.0, -4.0, 7.0);
        let p = Point::new(0.3, -1.2);
        let direct = b.apply(a.apply(p));
        let composed = a.then(b).apply(p);
        near(composed.x, direct.x);
        near(composed.y, direct.y);
    }
}

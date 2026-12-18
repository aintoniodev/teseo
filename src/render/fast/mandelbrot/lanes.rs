//! Carriles anchos de la iteración de Mandelbrot con refresco de carriles.
//!
//! Cada carril itera un punto hasta que escapa, llega al umbral o su órbita
//! repite exactamente un valor anterior (Brent con instantáneas en potencias de
//! dos). Cuando un carril termina, se carga el siguiente punto de la cola, así
//! que los carriles vivos no esperan a los lentos.

/// Carriles por trabajador: cuatro registros NEON de dos `f64`.
pub(super) const LANES: usize = 8;
/// Pasos seguidos entre dos revisiones de los carriles terminados.
const STEPS: usize = 4;

/// Punto pendiente: etiqueta, `c` y estado de la órbita tras `n` pasos.
#[derive(Clone, Copy, Debug)]
pub(super) struct Point {
    pub(super) tag: u32,
    pub(super) c: (f64, f64),
    z: (f64, f64),
    n: f64,
}

impl Point {
    /// Punto sin iterar: `z = 0`.
    pub(super) fn new(tag: u32, cx: f64, cy: f64) -> Self {
        Self {
            tag,
            c: (cx, cy),
            z: (0.0, 0.0),
            n: 0.0,
        }
    }
}

/// Resultado de un punto: escapó tras `n` iteraciones o no escapa nunca.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Escaped(u32),
    Black,
}

/// Distancia a la instantánea por debajo de la cual se busca un ciclo atractor.
const TOLERANCE: f64 = 1e-2;
/// Factor con que baja la tolerancia de un carril tras un candidato fallido.
const TOLERANCE_DROP: f64 = 1e-3;
/// Por debajo de esta tolerancia, el carril pasa a igualdad exacta.
const TOLERANCE_FLOOR: f64 = 1e-13;
/// Cota del módulo al cuadrado del multiplicador de un ciclo aceptado.
const MULTIPLIER_LIMIT: f64 = 0.999;
/// Residuo máximo al cuadrado de `f^p(z) - z` en un ciclo aceptado.
const CYCLE_RESIDUAL: f64 = 1e-24;
/// Pasos de Newton para afinar el punto del ciclo.
const NEWTON_STEPS: usize = 8;

/// Aplica `p` veces `z² + c` desde `z` y devuelve el punto final y la
/// derivada acumulada (el producto de los `2 z`), o `None` si escapa.
fn orbit(c: (f64, f64), z: (f64, f64), p: u32) -> Option<((f64, f64), (f64, f64))> {
    let (cx, cy) = c;
    let (mut zr, mut zi) = z;
    let (mut dr, mut di) = (1.0f64, 0.0f64);
    for _ in 0..p {
        let next_dr = 2.0 * (dr * zr - di * zi);
        di = 2.0 * (dr * zi + di * zr);
        dr = next_dr;
        let next_zr = (zr * zr - zi * zi) + cx;
        zi = (zr * zi) * 2.0 + cy;
        zr = next_zr;
        if zr * zr + zi * zi >= 4.0 || (dr * dr + di * di).is_nan() || dr * dr + di * di > 1e200 {
            return None;
        }
    }
    Some(((zr, zi), (dr, di)))
}

/// Primer número de pasos tras el que la órbita de `z` vuelve a menos de
/// `tolerance` de `z`, hasta `limit`.
fn return_period(c: (f64, f64), z: (f64, f64), tolerance: f64, limit: u32) -> Option<u32> {
    let (mut zr, mut zi) = z;
    for p in 1..=limit {
        let next_zr = (zr * zr - zi * zi) + c.0;
        zi = (zr * zi) * 2.0 + c.1;
        zr = next_zr;
        if zr * zr + zi * zi >= 4.0 {
            return None;
        }
        if (zr - z.0).abs() <= tolerance && (zi - z.1).abs() <= tolerance {
            return Some(p);
        }
    }
    None
}

/// Comprueba que la órbita que pasa cerca de `z` cae en un ciclo atractor.
///
/// Busca el periodo, afina el punto del ciclo con Newton sobre
/// `f^p(z) - z = 0` y mide su multiplicador (la derivada de `f^p`). Si su
/// módulo es menor que uno, el ciclo es atractor: atrae el único punto
/// crítico, `c` está en el interior del conjunto y la órbita no escapa nunca;
/// en `f64` el redondeo se contrae alrededor del ciclo. Para `c` exterior
/// todos los ciclos son repulsores, así que un punto que escapa tarde nunca
/// pasa esta prueba.
fn attracting_cycle(c: (f64, f64), z: (f64, f64), tolerance: f64, n: f64) -> bool {
    let limit = n.min(65_536.0) as u32;
    let Some(period) = return_period(c, z, tolerance, limit) else {
        return false;
    };
    let (mut zr, mut zi) = z;
    for _ in 0..NEWTON_STEPS {
        let Some(((wr, wi), (lr, li))) = orbit(c, (zr, zi), period) else {
            return false;
        };
        let (gr, gi) = (wr - zr, wi - zi);
        if gr * gr + gi * gi <= CYCLE_RESIDUAL {
            return lr * lr + li * li < MULTIPLIER_LIMIT;
        }
        let (er, ei) = (lr - 1.0, li);
        let den = er * er + ei * ei;
        if den.is_nan() || den <= 1e-30 {
            return false;
        }
        zr -= (gr * er + gi * ei) / den;
        zi -= (gi * er - gr * ei) / den;
    }
    false
}

/// Máscara de carril: todos los bits a uno si `b`.
#[inline(always)]
fn mask(b: bool) -> u64 {
    u64::from(b).wrapping_neg()
}

/// `a` donde la máscara vale uno y `b` donde vale cero.
#[inline(always)]
fn select(m: u64, a: f64, b: f64) -> f64 {
    f64::from_bits((a.to_bits() & m) | (b.to_bits() & !m))
}

/// Bits bajos de la mantisa de un `f64`. Un entero positivo con estos bits a
/// cero tiene como mucho tres cifras binarias significativas. Como el contador
/// de un carril vivo es múltiplo de `STEPS` al final de cada bloque, las
/// instantáneas caen en 4, 8, 12, 16, 20, 24, 28, 32, 40, 48…: ventanas de un
/// cuarto a un octavo del contador, que acotan lo que se itera de más tras
/// converger.
const LOW_MANTISSA: u64 = ((1 << 52) - 1) >> 2;

/// Estado de los carriles de un trabajador. Todo en palabras de 64 bits
/// (contador en `f64`, máscaras en `u64`) para que el paso se vectorice.
pub(super) struct Lanes {
    cx: [f64; LANES],
    cy: [f64; LANES],
    zr: [f64; LANES],
    zi: [f64; LANES],
    snap_r: [f64; LANES],
    snap_i: [f64; LANES],
    n: [f64; LANES],
    /// Uno si el carril tiene un punto.
    busy: [u64; LANES],
    /// Uno si el carril itera: ocupado y sin ciclo candidato.
    live: [u64; LANES],
    /// Uno si el carril siguió vivo durante todo el último bloque.
    moving: [u64; LANES],
    /// Tolerancia de la detección de ciclos del carril; cero, igualdad exacta.
    tolerance: [f64; LANES],
    tag: [u32; LANES],
    threshold: f64,
}

impl Lanes {
    pub(super) fn new(threshold: u32) -> Self {
        Self {
            cx: [0.0; LANES],
            cy: [0.0; LANES],
            zr: [0.0; LANES],
            zi: [0.0; LANES],
            snap_r: [0.0; LANES],
            snap_i: [0.0; LANES],
            n: [0.0; LANES],
            busy: [0; LANES],
            live: [0; LANES],
            moving: [0; LANES],
            tolerance: [0.0; LANES],
            tag: [0; LANES],
            threshold: f64::from(threshold),
        }
    }

    fn load(&mut self, lane: usize, point: Point) {
        self.cx[lane] = point.c.0;
        self.cy[lane] = point.c.1;
        self.zr[lane] = point.z.0;
        self.zi[lane] = point.z.1;
        self.snap_r[lane] = point.z.0;
        self.snap_i[lane] = point.z.1;
        self.n[lane] = point.n;
        self.busy[lane] = u64::MAX;
        self.live[lane] = u64::MAX;
        self.tolerance[lane] = TOLERANCE;
        self.tag[lane] = point.tag;
    }

    /// Itera todos los puntos que da `next` y entrega cada resultado a `done`
    /// con la etiqueta del punto. El resultado de cada punto no depende de los
    /// demás ni del orden.
    pub(super) fn run(
        &mut self,
        mut next: impl FnMut() -> Option<Point>,
        mut done: impl FnMut(u32, Outcome),
    ) {
        let mut source_open = true;
        loop {
            if source_open {
                for lane in 0..LANES {
                    if self.busy[lane] != 0 {
                        continue;
                    }
                    let Some(point) = next() else {
                        source_open = false;
                        break;
                    };
                    self.load(lane, point);
                }
            }
            if self.busy.iter().all(|&b| b == 0) {
                return;
            }
            while !self.block() {}
            self.harvest(&mut done);
        }
    }

    fn harvest(&mut self, done: &mut impl FnMut(u32, Outcome)) {
        for lane in 0..LANES {
            if self.busy[lane] & !self.moving[lane] == 0 {
                continue;
            }
            let n = self.n[lane];
            let outcome = if n >= self.threshold {
                Outcome::Black
            } else if self.live[lane] == 0 {
                let tolerance = self.tolerance[lane];
                let c = (self.cx[lane], self.cy[lane]);
                let z = (self.zr[lane], self.zi[lane]);
                if tolerance > 0.0 && !attracting_cycle(c, z, tolerance, n) {
                    // Candidato no confirmado: sigue con menos tolerancia.
                    let lower = tolerance * TOLERANCE_DROP;
                    self.tolerance[lane] = if lower < TOLERANCE_FLOOR { 0.0 } else { lower };
                    self.live[lane] = u64::MAX;
                    continue;
                }
                Outcome::Black
            } else {
                Outcome::Escaped(n as u32)
            };
            done(self.tag[lane], outcome);
            self.busy[lane] = 0;
            self.live[lane] = 0;
        }
    }

    /// `STEPS` pasos de todos los carriles y una comprobación de ciclo, sin
    /// ramas por carril. Devuelve si algún carril ocupado se ha parado.
    #[inline(always)]
    fn block(&mut self) -> bool {
        for _ in 0..STEPS {
            self.step();
        }
        let mut stopped = 0u64;
        for lane in 0..LANES {
            let (zr, zi, n) = (self.zr[lane], self.zi[lane], self.n[lane]);
            let moving = mask(zi * zi + zr * zr < 4.0) & mask(n < self.threshold) & self.live[lane];
            // Instantánea de Brent cuando el contador tiene pocas cifras binarias.
            let snap = moving & mask(n.to_bits() & LOW_MANTISSA == 0);
            let snap_r = select(snap, zr, self.snap_r[lane]);
            let snap_i = select(snap, zi, self.snap_i[lane]);
            let tol = self.tolerance[lane];
            let close = mask((zr - snap_r).abs() <= tol) & mask((zi - snap_i).abs() <= tol);
            let repeat = moving & !snap & close;
            self.snap_r[lane] = snap_r;
            self.snap_i[lane] = snap_i;
            self.live[lane] &= !repeat;
            self.moving[lane] = moving & !repeat;
            stopped |= self.busy[lane] & !self.moving[lane];
        }
        stopped != 0
    }

    /// Un paso de todos los carriles. Un carril que escapa, llega al umbral o
    /// tiene un ciclo candidato queda congelado.
    #[inline(always)]
    fn step(&mut self) {
        let threshold = self.threshold;
        for lane in 0..LANES {
            let zr = self.zr[lane];
            let zi = self.zi[lane];
            let n = self.n[lane];
            let zr2 = zr * zr;
            let zi2 = zi * zi;
            let go = mask(zi2 + zr2 < 4.0) & mask(n < threshold) & self.live[lane];
            self.zr[lane] = select(go, (zr2 - zi2) + self.cx[lane], zr);
            self.zi[lane] = select(go, (zr * zi) * 2.0 + self.cy[lane], zi);
            self.n[lane] = n + f64::from_bits(go & 1.0f64.to_bits());
        }
    }
}

/// Primera pasada en bloques fijos de carriles, sin refresco: la mayoría de
/// los puntos exteriores escapan en pocas iteraciones y aquí salen sin el
/// coste de entrar y salir de `Lanes`. Los que siguen vivos tras
/// `PREPASS_STEPS` pasos van a la cola y siguen en `Lanes`.
pub(super) struct Prepass {
    cx: [f64; LANES],
    cy: [f64; LANES],
    tag: [u32; LANES],
    len: usize,
    threshold: f64,
}

/// Pasos de la primera pasada.
const PREPASS_STEPS: usize = 8;

impl Prepass {
    pub(super) fn new(threshold: u32) -> Self {
        Self {
            cx: [0.0; LANES],
            cy: [0.0; LANES],
            tag: [0; LANES],
            len: 0,
            threshold: f64::from(threshold),
        }
    }

    /// Añade un punto; al llenar el bloque, lo itera.
    pub(super) fn push(
        &mut self,
        point: Point,
        survivors: &mut Vec<Point>,
        done: &mut impl FnMut(u32, Outcome),
    ) {
        let lane = self.len;
        self.tag[lane] = point.tag;
        self.cx[lane] = point.c.0;
        self.cy[lane] = point.c.1;
        self.len += 1;
        if self.len == LANES {
            self.flush(survivors, done);
        }
    }

    /// Itera el bloque pendiente, aunque no esté lleno.
    pub(super) fn flush(
        &mut self,
        survivors: &mut Vec<Point>,
        done: &mut impl FnMut(u32, Outcome),
    ) {
        if self.len == 0 {
            return;
        }
        let mut zr = [0.0f64; LANES];
        let mut zi = [0.0f64; LANES];
        let mut n = [0.0f64; LANES];
        for _ in 0..PREPASS_STEPS {
            let mut any = 0u64;
            for lane in 0..LANES {
                let (r, i) = (zr[lane], zi[lane]);
                let r2 = r * r;
                let i2 = i * i;
                let go = mask(i2 + r2 < 4.0) & mask(n[lane] < self.threshold);
                zr[lane] = select(go, (r2 - i2) + self.cx[lane], r);
                zi[lane] = select(go, (r * i) * 2.0 + self.cy[lane], i);
                n[lane] += f64::from_bits(go & 1.0f64.to_bits());
                any |= go;
            }
            // Lejos del conjunto, todo el bloque escapa en pocos pasos.
            if any == 0 {
                break;
            }
        }
        for lane in 0..self.len {
            let (r, i) = (zr[lane], zi[lane]);
            if n[lane] >= self.threshold {
                done(self.tag[lane], Outcome::Black);
            } else if i * i + r * r >= 4.0 {
                done(self.tag[lane], Outcome::Escaped(n[lane] as u32));
            } else {
                // Sigue en `Lanes` desde donde se quedó.
                survivors.push(Point {
                    tag: self.tag[lane],
                    c: (self.cx[lane], self.cy[lane]),
                    z: (r, i),
                    n: n[lane],
                });
            }
        }
        self.len = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(cx: f64, cy: f64, threshold: u32) -> Outcome {
        let (mut zr, mut zi) = (0.0f64, 0.0f64);
        let mut n = 0u32;
        while n < threshold {
            let zr2 = zr * zr;
            let zi2 = zi * zi;
            if zi2 + zr2 >= 4.0 {
                return Outcome::Escaped(n);
            }
            let next_r = (zr2 - zi2) + cx;
            zi = (zr * zi) * 2.0 + cy;
            zr = next_r;
            n += 1;
        }
        Outcome::Black
    }

    #[test]
    fn lanes_match_scalar_loop() {
        let mut points = Vec::new();
        for i in 0..40 {
            for j in 0..40 {
                points.push((-2.1 + 2.8 * i as f64 / 39.0, -1.4 + 2.8 * j as f64 / 39.0));
            }
        }
        let mut lanes = Lanes::new(3000);
        let mut it = points.iter().enumerate();
        let mut got = vec![None; points.len()];
        lanes.run(
            || it.next().map(|(k, &(x, y))| Point::new(k as u32, x, y)),
            |tag, outcome| got[tag as usize] = Some(outcome),
        );
        for (k, &(x, y)) in points.iter().enumerate() {
            assert_eq!(got[k], Some(scalar(x, y, 3000)), "c = ({x}, {y})");
        }
    }
}

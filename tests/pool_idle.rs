//! Un pool sin trabajo deja de gastar CPU pasado el presupuesto de giro.
//! Va solo en su archivo (su propio proceso): la CPU es la del proceso entero.

use std::time::Duration;
use teseo::sys::process_cpu_time;

#[test]
fn idle_pool_stops_spinning() {
    teseo::pool::warm_up();
    // Pasa de largo el presupuesto de giro de los hilos recién creados.
    std::thread::sleep(Duration::from_millis(100));
    let before = process_cpu_time();
    std::thread::sleep(Duration::from_millis(100));
    let spent = process_cpu_time() - before;
    assert!(
        spent < Duration::from_millis(5),
        "el pool ocioso gastó {spent:?} de CPU en 100 ms"
    );
}

#[test]
fn single_thread_creates_no_pool() {
    // Con un hilo `warm_up` no crea ninguno; este proceso no los usa.
    if std::env::var("TESEO_THREADS").as_deref() != Ok("1") {
        return;
    }
    teseo::pool::warm_up();
    std::thread::sleep(Duration::from_millis(20));
    let before = process_cpu_time();
    std::thread::sleep(Duration::from_millis(20));
    assert!(process_cpu_time() - before < Duration::from_millis(2));
}

#[test]
fn cheap_wake_means_rouse_and_wait_returns_at_once() {
    teseo::pool::warm_up();
    std::thread::sleep(Duration::from_millis(30));
    // Si esta máquina, con esta carga, midió el despertar caro, el pool gira
    // a propósito y la prueba no dice nada.
    if teseo::sys::measured_wake_us() >= 400 {
        return;
    }
    let start = std::time::Instant::now();
    assert!(teseo::pool::rouse_and_wait());
    assert!(start.elapsed() < Duration::from_millis(5));
}

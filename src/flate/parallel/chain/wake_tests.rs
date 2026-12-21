//! A quien duerme solo se le avisa cuando hay algo que hacer, y con la cola
//! de bytes en vuelo llena solo cuando ha bajado a la mitad.

use super::super::tests::{config_with_cap, stored_blocks_stream};
use super::{Shared, build_shared};

const LIMIT: usize = 100 << 20;
const RESERVE: usize = 1 << 20;

fn shared(payload: &[u8]) -> Shared<'_> {
    let mut state = build_shared(payload, config_with_cap(4, 64, 64 << 10), None, None);
    state.in_flight_limit = LIMIT;
    state.decode_reserve = RESERVE;
    // El plan que espera la cadena ya está en marcha: lo único que queda es la
    // cola de los demás.
    state.plans[0].issued = true;
    state
}

fn payload() -> Vec<u8> {
    let (stream, _) = stored_blocks_stream(200);
    stream[2..].to_vec()
}

#[test]
fn full_queue_wakes_producers_only_below_half() {
    let payload = payload();
    let mut state = shared(&payload);
    assert!(state.plans.len() > 2, "la prueba necesita varios planes");
    state.in_flight_bytes = LIMIT * 3 / 10;
    assert!(state.sleepers_have_work(), "con margen debe avisar");
    state.in_flight_bytes = LIMIT * 6 / 10;
    assert!(!state.sleepers_have_work(), "sobre la mitad no avisa");
    state.in_flight_bytes = LIMIT * 99 / 100;
    assert!(!state.sleepers_have_work(), "llena no avisa");
    state.in_flight_bytes = LIMIT * 49 / 100;
    assert!(state.sleepers_have_work(), "bajo la mitad vuelve a avisar");
}

#[test]
fn decodes_in_progress_count_against_the_half() {
    let payload = payload();
    let mut state = shared(&payload);
    state.in_flight_bytes = LIMIT / 4;
    state.active_decodes = 30;
    assert!(!state.sleepers_have_work());
    state.active_decodes = 2;
    assert!(state.sleepers_have_work());
}

#[test]
fn abort_and_end_of_stream_always_wake() {
    let payload = payload();
    let mut state = shared(&payload);
    state.in_flight_bytes = LIMIT;
    state.abort = true;
    assert!(state.sleepers_have_work());
    state.abort = false;
    state.stream_finished = true;
    assert!(state.sleepers_have_work());
}

#[test]
fn the_plan_the_chain_waits_for_wakes_even_with_a_full_queue() {
    let payload = payload();
    let mut state = shared(&payload);
    state.in_flight_bytes = LIMIT;
    assert!(!state.sleepers_have_work());
    state.plans[0].issued = false;
    assert!(
        state.sleepers_have_work(),
        "sin ese plan la cadena no avanza"
    );
}

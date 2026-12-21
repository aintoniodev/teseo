//! Diagnóstico de una medida: lo que gastó el proceso en un paso.

use crate::pool;
use crate::sys::{Usage, threads};

/// Toma los contadores al empezar un paso y, al acabar, da lo gastado como un
/// objeto JSON para la línea de ese paso. Dice si el paso esperó al disco
/// (`disco`, `bloques`), a otros procesos (`cpu` muy por debajo del tiempo por
/// `hilos`, con muchos `cambios`) o a sus propios hilos (`despertar_us`,
/// `esperas`, `espera_ms`).
pub struct Probe {
    usage: Usage,
}

impl Probe {
    /// Empieza a contar.
    pub fn start() -> Self {
        threads::take_stats();
        Self {
            usage: Usage::now(),
        }
    }

    /// Lo gastado desde `start`, como objeto JSON.
    pub fn finish(self) -> String {
        let used = Usage::now().since(self.usage);
        let pool = threads::take_stats();
        let wake_mean_us = pool.wake_ns.checked_div(pool.tasks).unwrap_or(0) / 1000;
        format!(
            "{{\"cpu\":{:.6},\"fallos\":{},\"disco\":{},\"bloques\":{},\"cambios\":{},\
             \"hilos\":{},\"regiones\":{},\"tareas\":{},\"despertar_us\":[{},{}],\
             \"esperas\":{},\"espera_ms\":{:.3},\"despertar_medido_us\":[{},{}]}}",
            used.cpu,
            used.faults,
            used.disk_faults,
            used.blocks_in,
            used.switches,
            pool::thread_count(),
            pool.regions,
            pool.tasks,
            wake_mean_us,
            pool.wake_max_ns / 1000,
            pool.waits,
            pool.wait_ns as f64 / 1e6,
            threads::measured_wake_us(),
            threads::wake_cost().as_micros(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Probe;

    #[test]
    fn finish_gives_a_json_object_with_every_field() {
        let probe = Probe::start();
        let text = probe.finish();
        assert!(text.starts_with('{') && text.ends_with('}'), "{text}");
        for key in [
            "cpu",
            "fallos",
            "disco",
            "bloques",
            "cambios",
            "hilos",
            "regiones",
            "tareas",
            "despertar_us",
            "esperas",
            "espera_ms",
            "despertar_medido_us",
        ] {
            assert!(text.contains(&format!("\"{key}\":")), "falta {key}: {text}");
        }
        assert!(!text.contains("error"), "{text}");
    }
}

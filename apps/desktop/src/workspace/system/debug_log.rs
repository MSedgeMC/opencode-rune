//! Lightweight `RUST_LOG`-gated stderr logger for the `log` facade so diagnostic `log::debug!`
//! records emit when opted in without waking at startup or flooding `wgpu`/`naga` internals.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::OnceLock;

    use log::{Level, LevelFilter, Metadata, Record};

    struct FilterLogger {
        default_level: LevelFilter,
        rules: Vec<(String, LevelFilter)>,
    }

    impl FilterLogger {
        fn parse(spec: &str) -> Option<Self> {
            let trimmed = spec.trim();
            if trimmed.is_empty() {
                return None;
            }
            let mut default_level = LevelFilter::Off;
            let mut rules = Vec::new();
            for part in trimmed.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                match part.split_once('=') {
                    Some((target, lvl)) => {
                        if let Some(f) = parse_level(lvl.trim()) {
                            rules.push((target.trim().replace('-', "_"), f));
                        }
                    }
                    None => {
                        if let Some(f) = parse_level(part) {
                            default_level = f;
                        } else {
                            rules.push((part.replace('-', "_"), LevelFilter::Trace));
                        }
                    }
                }
            }
            (default_level != LevelFilter::Off || !rules.is_empty())
                .then_some(Self { default_level, rules })
        }

        fn level_for(&self, target: &str) -> LevelFilter {
            let mut best: Option<(usize, LevelFilter)> = None;
            for (prefix, lvl) in &self.rules {
                if (target == prefix || target.starts_with(&format!("{prefix}::")))
                    && best.is_none_or(|(len, _)| prefix.len() >= len)
                {
                    best = Some((prefix.len(), *lvl));
                }
            }
            if let Some((_, lvl)) = best {
                return lvl;
            }
            // Keep bare `RUST_LOG=debug` quiet across noisy graphics/shader crates unless named.
            if (target.starts_with("wgpu") || target.starts_with("naga"))
                && self.default_level > LevelFilter::Warn
            {
                return LevelFilter::Warn;
            }
            self.default_level
        }

        fn max_level(&self) -> LevelFilter {
            self.rules.iter().map(|(_, l)| *l).fold(self.default_level, Ord::max)
        }
    }

    fn parse_level(s: &str) -> Option<LevelFilter> {
        match s.to_ascii_lowercase().as_str() {
            "off" | "0" => Some(LevelFilter::Off),
            "error" => Some(LevelFilter::Error),
            "warn" => Some(LevelFilter::Warn),
            "info" => Some(LevelFilter::Info),
            "debug" => Some(LevelFilter::Debug),
            "trace" => Some(LevelFilter::Trace),
            _ => None,
        }
    }

    impl log::Log for FilterLogger {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            let limit = self.level_for(metadata.target());
            limit >= metadata.level()
        }

        fn log(&self, record: &Record<'_>) {
            if !self.enabled(record.metadata()) {
                return;
            }
            let lvl = match record.level() {
                Level::Error => "ERROR",
                Level::Warn => "WARN",
                Level::Info => "INFO",
                Level::Debug => "DEBUG",
                Level::Trace => "TRACE",
            };
            eprintln!("[{lvl} {}] {}", record.target(), record.args());
        }

        fn flush(&self) {}
    }

    static LOGGER: OnceLock<FilterLogger> = OnceLock::new();

    pub fn init() {
        let Some(spec) = std::env::var_os("RUST_LOG").and_then(|v| v.into_string().ok()) else {
            return;
        };
        let Some(parsed) = FilterLogger::parse(&spec) else { return };
        let max = parsed.max_level();
        let logger = LOGGER.get_or_init(|| parsed);
        if log::set_logger(logger).is_ok() {
            log::set_max_level(max);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn init() {
    #[cfg(not(target_arch = "wasm32"))]
    native::init();
}
use super::*;

#[derive(Clone, Default)]
pub(crate) struct ModelCache(pub(super) Arc<RwLock<Option<(String, Instant)>>>);

impl ModelCache {
    pub(crate) fn record(&self, model: &str) {
        *self.0.write().expect("model cache") = Some((model.to_owned(), Instant::now()));
    }

    pub(crate) fn touch(&self) {
        if let Some((_, at)) = self.0.write().expect("model cache").as_mut() {
            *at = Instant::now();
        }
    }

    pub(crate) fn clear(&self) {
        *self.0.write().expect("model cache") = None;
    }

    pub(crate) fn loses_warm_prefix(
        &self,
        target: &str,
        ttl: noa_code_anthropic::CacheTtl,
    ) -> bool {
        use noa_code_anthropic::CacheTtl;

        let lifetime = match ttl {
            CacheTtl::Disabled => return false,
            CacheTtl::FiveMinutes => Duration::from_secs(300),
            CacheTtl::OneHour => Duration::from_secs(3600),
        };
        self.0
            .read()
            .expect("model cache")
            .as_ref()
            .is_some_and(|(model, at)| model != target && at.elapsed() < lifetime)
    }
}

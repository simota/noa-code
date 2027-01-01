use noa_code_core::TokenUsage;

#[derive(Clone, Default)]
pub(super) struct Total {
    pub(super) tokens: [u64; 4],
    pub(super) web_search_requests: u64,
    pub(super) nanodollars: u128,
    pub(super) unpriced: usize,
    pub(super) cost_basis: &'static str,
}

impl Total {
    pub(super) fn add(
        &mut self,
        tokens: [u64; 4],
        web_search_requests: Option<u64>,
        price: Option<Charge>,
    ) {
        for (total, count) in self.tokens.iter_mut().zip(tokens) {
            *total = total.saturating_add(count);
        }
        self.web_search_requests = self
            .web_search_requests
            .saturating_add(web_search_requests.unwrap_or_default());
        match price {
            Some(price) => {
                self.nanodollars = self.nanodollars.saturating_add(price.nanodollars);
                self.cost_basis = price.basis;
                self.unpriced += usize::from(price.basis == "unknown");
            }
            None => {
                self.unpriced += 1;
                self.cost_basis = "unknown";
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Charge {
    pub(super) nanodollars: u128,
    pub(super) basis: &'static str,
}

pub(super) fn usd(nanodollars: u128) -> f64 {
    nanodollars as f64 / 1_000_000_000.0
}

pub(super) fn dollars(nanodollars: u128) -> String {
    let rounded = nanodollars.saturating_add(50_000) / 100_000;
    format!("${}.{:04}", rounded / 10_000, rounded % 10_000)
}

pub(crate) fn counts(usage: &TokenUsage) -> [u64; 4] {
    let read = usage.cache_read_input_tokens.unwrap_or_default();
    let write = usage.cache_write_input_tokens.unwrap_or_default();
    [
        usage
            .input_tokens
            .unwrap_or_default()
            .saturating_sub(read)
            .saturating_sub(write),
        usage.output_tokens.unwrap_or_default(),
        read,
        write,
    ]
}

pub(crate) fn display_counts([input, output, read, write]: [u64; 4]) -> String {
    format!("{input} input, {output} output, {read} cache read, {write} cache write")
}

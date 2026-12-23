use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_code_core::{ModelError, Pdf, encode_base64, network::is_public_ip};
use reqwest::{Response, StatusCode, Url, header};

use super::WebFetchTiming;

const FETCH_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_SILENCE_MS: u64 = 30_000;
const MAX_SILENCE_MS: u64 = 60_000;
const CACHE_TTL: Duration = Duration::from_secs(900);
const CACHE_PAGES: usize = 32;
const CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const MAX_TEXT_CHARS: usize = 100_000;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PDF_BYTES: usize = 10 * 1024 * 1024;

pub(super) enum Fetch {
    Redirect(Url),
    Page(Arc<DownloadedPage>),
}

pub(super) struct DownloadedPage {
    pub(super) url: Url,
    pub(super) content: Page,
    pub(super) download_limit_reached: bool,
    redirects: Vec<Url>,
}

pub(super) enum Page {
    Text(String),
    Pdf(Pdf),
}

pub(super) enum PageWindow<'a> {
    Text(&'a str),
    Pdf(&'a Pdf),
}

impl Page {
    pub(super) fn window(
        &self,
        offset: usize,
    ) -> Result<(PageWindow<'_>, Option<usize>), ModelError> {
        match self {
            Self::Text(text) => {
                let (start, _) = text.char_indices().nth(offset).ok_or_else(|| {
                    protocol("WebFetch offset is beyond the downloaded page text")
                })?;
                let rest = &text[start..];
                let (chunk, next) = match rest.char_indices().nth(MAX_TEXT_CHARS) {
                    Some((end, _)) => (&rest[..end], Some(offset + MAX_TEXT_CHARS)),
                    None => (rest, None),
                };
                Ok((PageWindow::Text(chunk), next))
            }
            Self::Pdf(pdf) if offset == 0 => Ok((PageWindow::Pdf(pdf), None)),
            Self::Pdf(_) => Err(protocol("WebFetch offsets apply to text pages")),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Media {
    Text,
    Pdf,
}

#[derive(Clone)]
pub(crate) struct LocalFetch {
    deadline: Duration,
    cache_ttl: Duration,
    silence: Duration,
    cache: Arc<Mutex<PageCache>>,
}

impl Default for LocalFetch {
    fn default() -> Self {
        Self::new(WebFetchTiming::default())
    }
}

impl LocalFetch {
    pub(super) fn new(timing: WebFetchTiming) -> Self {
        let silence_ms = match timing.silence_ms {
            None => DEFAULT_SILENCE_MS,
            Some(0) => MAX_SILENCE_MS,
            Some(ms) => ms.min(MAX_SILENCE_MS),
        };
        Self {
            deadline: timing
                .deadline_ms
                .map_or(FETCH_TIMEOUT, Duration::from_millis),
            cache_ttl: timing
                .cache_ttl_ms
                .filter(|ms| *ms > 0)
                .map_or(CACHE_TTL, Duration::from_millis),
            silence: Duration::from_millis(silence_ms),
            cache: Arc::default(),
        }
    }

    pub(super) async fn fetch(
        &self,
        url: &Url,
        allow_redirect: impl Fn(&Url) -> bool,
    ) -> Result<Fetch, ModelError> {
        self.fetch_with(url, allow_redirect, |policy| {
            download(url, policy, self.silence)
        })
        .await
    }

    async fn fetch_with<P, F>(
        &self,
        url: &Url,
        allow_redirect: P,
        download: impl FnOnce(P) -> F,
    ) -> Result<Fetch, ModelError>
    where
        P: Fn(&Url) -> bool,
        F: Future<Output = Result<Fetch, ModelError>>,
    {
        let cached = self.cache.lock().expect("WebFetch page cache").get(
            url,
            Instant::now(),
            self.cache_ttl,
        );
        if let Some(page) = cached {
            return Ok(
                match page.redirects.iter().find(|url| !allow_redirect(url)) {
                    Some(next) => Fetch::Redirect(next.clone()),
                    None => Fetch::Page(page),
                },
            );
        }

        let fetched = self.before_deadline(download(allow_redirect)).await?;
        if let Fetch::Page(page) = &fetched {
            self.cache.lock().expect("WebFetch page cache").insert(
                url.clone(),
                page.clone(),
                Instant::now(),
                self.cache_ttl,
            );
        }
        Ok(fetched)
    }

    async fn before_deadline(
        &self,
        download: impl Future<Output = Result<Fetch, ModelError>>,
    ) -> Result<Fetch, ModelError> {
        if self.deadline.is_zero() {
            return download.await;
        }
        tokio::time::timeout(self.deadline, download)
            .await
            .map_err(|_| ModelError::Transport("WebFetch download timed out".into()))?
    }
}

#[derive(Default)]
struct PageCache(VecDeque<CachedPage>);

struct CachedPage {
    original_url: Url,
    page: Arc<DownloadedPage>,
    fetched_at: Instant,
    bytes: usize,
}

impl PageCache {
    fn get(&mut self, url: &Url, now: Instant, ttl: Duration) -> Option<Arc<DownloadedPage>> {
        self.expire(now, ttl);
        let index = self.0.iter().position(|entry| &entry.original_url == url)?;
        let entry = self.0.remove(index).expect("matching WebFetch cache entry");
        let page = entry.page.clone();
        self.0.push_back(entry);
        Some(page)
    }

    fn insert(&mut self, url: Url, page: Arc<DownloadedPage>, now: Instant, ttl: Duration) {
        let body_bytes = match &page.content {
            Page::Text(text) => text.len(),
            Page::Pdf(pdf) => pdf.base64().len() + pdf.filename.len(),
        };
        let bytes = body_bytes
            + url.as_str().len()
            + page.url.as_str().len()
            + page
                .redirects
                .iter()
                .map(|url| url.as_str().len())
                .sum::<usize>();
        if bytes > CACHE_BYTES {
            return;
        }
        self.expire(now, ttl);
        self.0.retain(|entry| entry.original_url != url);
        self.0.push_back(CachedPage {
            original_url: url,
            page,
            fetched_at: now,
            bytes,
        });
        let mut total: usize = self.0.iter().map(|entry| entry.bytes).sum();
        while self.0.len() > CACHE_PAGES || total > CACHE_BYTES {
            total -= self.0.pop_front().expect("overfilled WebFetch cache").bytes;
        }
    }

    fn expire(&mut self, now: Instant, ttl: Duration) {
        self.0
            .retain(|entry| now.duration_since(entry.fetched_at) < ttl);
    }
}

async fn download(
    url: &Url,
    allow_redirect: impl Fn(&Url) -> bool,
    silence: Duration,
) -> Result<Fetch, ModelError> {
    let mut current = url.clone();
    let mut followed = Vec::new();
    for redirects in 0..=MAX_REDIRECTS {
        let response = wait_for_data(silence, request(&current)).await??;
        if follows_location(response.status()) {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|location| location.to_str().ok())
                .ok_or_else(|| protocol("WebFetch redirect has no valid Location header"))?;
            let (next, same_site) = redirect_target(&current, location)?;
            if !same_site || !allow_redirect(&next) {
                return Ok(Fetch::Redirect(next));
            }
            if redirects == MAX_REDIRECTS {
                return Err(protocol("WebFetch reached the redirect limit"));
            }
            followed.push(next.clone());
            current = next;
        } else {
            if !response.status().is_success() {
                return Err(protocol(format!(
                    "The page returned HTTP {}",
                    response.status().as_u16()
                )));
            }
            let (content, download_limit_reached) = read_page(response, &current, silence).await?;
            return Ok(Fetch::Page(Arc::new(DownloadedPage {
                url: current,
                content,
                download_limit_reached,
                redirects: followed,
            })));
        }
    }
    unreachable!("the final redirect returns an error")
}

async fn wait_for_data<T>(
    silence: Duration,
    next: impl Future<Output = T>,
) -> Result<T, ModelError> {
    tokio::time::timeout(silence, next)
        .await
        .map_err(|_| ModelError::Transport(format!("No data for {}s", silence.as_secs_f64())))
}

async fn request(url: &Url) -> Result<Response, ModelError> {
    let host = public_host(url)?;
    let addresses: Vec<_> = tokio::net::lookup_host((host, 0))
        .await
        .map_err(|_| ModelError::Transport("Cannot resolve the WebFetch host".into()))?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        return Err(protocol(
            "The WebFetch host must resolve to public addresses",
        ));
    }
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| ModelError::Transport("Cannot initialize the WebFetch HTTP client".into()))?
        .get(url.clone())
        .header(header::USER_AGENT, "noa-code")
        .header(
            header::ACCEPT,
            "text/markdown, text/html;q=0.9, text/plain;q=0.8, application/pdf;q=0.8, */*;q=0.1",
        )
        .send()
        .await
        .map_err(|_| ModelError::Transport("Cannot download the requested page".into()))
}

fn public_host(url: &Url) -> Result<&str, ModelError> {
    url.domain()
        .filter(|host| {
            let host = host.trim_end_matches('.');
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && host.contains('.')
                && !host.ends_with(".localhost")
        })
        .ok_or_else(|| protocol("WebFetch requires an HTTP(S) URL with a public domain name"))
}

fn follows_location(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn redirect_target(current: &Url, location: &str) -> Result<(Url, bool), ModelError> {
    let mut next = current
        .join(location)
        .map_err(|_| protocol("WebFetch redirect URL is invalid"))?;
    let host = public_host(&next)?.trim_end_matches('.');
    let original = public_host(current)?.trim_end_matches('.');
    let same_site = host == original
        || host.strip_prefix("www.") == Some(original)
        || original.strip_prefix("www.") == Some(host);
    let downgrade = current.scheme() == "https" && next.scheme() == "http";
    next.set_fragment(None);
    Ok((next, same_site && !downgrade))
}

fn media_type(content_type: Option<&str>, url: &Url) -> Result<Media, ModelError> {
    let media = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let pdf_path = url
        .path()
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("pdf"));
    match media.as_str() {
        "application/pdf" => Ok(Media::Pdf),
        "" | "application/octet-stream" if pdf_path => Ok(Media::Pdf),
        "" | "application/json" | "application/xml" | "application/xhtml+xml" => Ok(Media::Text),
        media if media.starts_with("text/") => Ok(Media::Text),
        _ => Err(protocol("WebFetch requires a text page or PDF")),
    }
}

async fn read_page(
    mut response: Response,
    url: &Url,
    silence: Duration,
) -> Result<(Page, bool), ModelError> {
    let media = media_type(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        url,
    )?;
    let limit = match media {
        Media::Text => MAX_TEXT_BYTES,
        Media::Pdf => MAX_PDF_BYTES,
    };
    if media == Media::Pdf
        && response
            .content_length()
            .is_some_and(|length| length > limit as u64)
    {
        return Err(protocol("The PDF exceeds the WebFetch size limit"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = wait_for_data(silence, response.chunk())
        .await?
        .map_err(|_| ModelError::Transport("Cannot read the WebFetch response".into()))?
    {
        let remaining = limit - bytes.len();
        if media == Media::Pdf && chunk.len() > remaining {
            return Err(protocol("The PDF exceeds the WebFetch size limit"));
        }
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if media == Media::Text && bytes.len() == limit {
            break;
        }
    }
    let download_limit_reached = media == Media::Text && bytes.len() == limit;
    decode(media, bytes, url).map(|page| (page, download_limit_reached))
}

fn decode(media: Media, bytes: Vec<u8>, url: &Url) -> Result<Page, ModelError> {
    match media {
        Media::Text => {
            let text = String::from_utf8_lossy(&bytes);
            if text.trim().is_empty() || text.contains('\0') {
                return Err(protocol("The page did not contain readable text"));
            }
            Ok(Page::Text(text.into_owned()))
        }
        Media::Pdf => {
            let name = url
                .path_segments()
                .and_then(|mut parts| parts.next_back())
                .filter(|name| !name.is_empty())
                .unwrap_or("document.pdf");
            if !bytes.starts_with(b"%PDF-") {
                return Err(protocol("The response was not a PDF document"));
            }
            let pdf =
                Pdf::from_base64(name.to_owned(), &encode_base64(&bytes)).expect("base64 PDF body");
            Ok(Page::Pdf(pdf))
        }
    }
}

fn protocol(message: impl Into<String>) -> ModelError {
    ModelError::Protocol(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fetched_page_is_reused_across_clones_and_rechecks_each_redirect() {
        let original = Url::parse("https://docs.example.test/start").unwrap();
        let intermediate = Url::parse("https://www.docs.example.test/first").unwrap();
        let final_url = original.join("final").unwrap();
        let page = Arc::new(DownloadedPage {
            url: final_url.clone(),
            redirects: vec![intermediate.clone(), final_url.clone()],
            content: Page::Text("First item. Second item.".into()),
            download_limit_reached: false,
        });
        let fetcher = LocalFetch::default();
        let first = fetcher
            .fetch_with(&original, |_| true, |_| async { Ok(Fetch::Page(page)) })
            .await
            .unwrap();
        assert!(matches!(first, Fetch::Page(_)));

        let cached = fetcher
            .clone()
            .fetch_with(
                &original,
                |_| true,
                |_| async { panic!("a cached page must not be downloaded again") },
            )
            .await
            .unwrap();
        assert!(matches!(cached, Fetch::Page(page) if page.url == final_url
            && matches!(&page.content, Page::Text(text) if text == "First item. Second item.")));
        let denied = fetcher
            .fetch_with(
                &original,
                |url| url != &intermediate,
                |_| async { panic!("a blocked redirect must not be downloaded again") },
            )
            .await
            .unwrap();
        assert!(matches!(denied, Fetch::Redirect(url) if url == intermediate));
    }

    #[tokio::test]
    async fn web_fetch_retries_downloads_that_returned_only_a_redirect() {
        let original = Url::parse("https://docs.example.test/start").unwrap();
        let other_site = Url::parse("https://another.example.test/").unwrap();
        let fetcher = LocalFetch::default();
        let redirect = fetcher
            .fetch_with(
                &original,
                |_| true,
                |_| async { Ok(Fetch::Redirect(other_site.clone())) },
            )
            .await
            .unwrap();
        assert!(matches!(redirect, Fetch::Redirect(url) if url == other_site));

        let loaded = fetcher
            .fetch_with(
                &original,
                |_| true,
                |_| async {
                    Ok(Fetch::Page(Arc::new(DownloadedPage {
                        url: original.clone(),
                        redirects: Vec::new(),
                        content: Page::Text("Now here".into()),
                        download_limit_reached: false,
                    })))
                },
            )
            .await
            .unwrap();
        assert!(matches!(loaded, Fetch::Page(_)));
    }

    #[test]
    fn web_fetch_cache_expires_from_download_time_and_keeps_recently_used_pages() {
        let mut cache = PageCache::default();
        let now = Instant::now();
        let ttl = Duration::from_millis(7);
        let base = Url::parse("https://docs.example.test/").unwrap();
        let insert = |cache: &mut PageCache, index: usize, time| {
            let url = base.join(&index.to_string()).unwrap();
            let page = Arc::new(DownloadedPage {
                url: url.clone(),
                redirects: Vec::new(),
                content: Page::Text("data".into()),
                download_limit_reached: false,
            });
            cache.insert(url, page, time, ttl);
        };
        for index in 0..CACHE_PAGES {
            insert(&mut cache, index, now);
        }
        let kept = base.join("0").unwrap();
        let before_expiry = now + Duration::from_millis(6);
        assert!(cache.get(&kept, before_expiry, ttl).is_some());
        insert(&mut cache, CACHE_PAGES, before_expiry);
        assert!(
            cache
                .get(&base.join("1").unwrap(), before_expiry, ttl)
                .is_none()
        );
        assert!(cache.get(&kept, now + ttl, ttl).is_none());
    }

    #[tokio::test]
    async fn web_fetch_timing_applies_defaults_and_interrupts_pending_downloads() {
        let defaults = LocalFetch::default();
        assert_eq!(defaults.deadline, Duration::from_secs(300));
        assert_eq!(defaults.cache_ttl, Duration::from_secs(900));
        let limited = LocalFetch::new(WebFetchTiming {
            deadline_ms: Some(1),
            cache_ttl_ms: Some(20),
            ..WebFetchTiming::default()
        });
        assert_eq!(limited.cache_ttl, Duration::from_millis(20));
        let timed = limited.before_deadline(std::future::pending()).await;
        assert!(
            matches!(timed, Err(ModelError::Transport(message)) if message == "WebFetch download timed out")
        );

        let unlimited = LocalFetch::new(WebFetchTiming {
            deadline_ms: Some(0),
            cache_ttl_ms: Some(0),
            ..WebFetchTiming::default()
        });
        assert_eq!(unlimited.deadline, Duration::ZERO);
        assert_eq!(unlimited.cache_ttl, Duration::from_secs(900));
    }

    #[tokio::test]
    async fn web_fetch_silence_has_a_transport_cap_and_detects_stalls_without_an_overall_deadline()
    {
        assert_eq!(LocalFetch::default().silence, Duration::from_secs(30));
        for configured in [0, 60_001] {
            let fetcher = LocalFetch::new(WebFetchTiming {
                silence_ms: Some(configured),
                ..WebFetchTiming::default()
            });
            assert_eq!(fetcher.silence, Duration::from_secs(60));
        }
        let fetcher = LocalFetch::new(WebFetchTiming {
            deadline_ms: Some(0),
            silence_ms: Some(10),
            ..WebFetchTiming::default()
        });
        let result = fetcher
            .before_deadline(async {
                assert_eq!(
                    wait_for_data(fetcher.silence, std::future::ready(b"some data")).await?,
                    b"some data"
                );
                wait_for_data(fetcher.silence, std::future::pending()).await
            })
            .await;
        assert!(
            matches!(result, Err(ModelError::Transport(message)) if message == "No data for 0.01s")
        );
    }

    #[test]
    fn redirects_follow_the_same_site_and_return_other_destinations() {
        let start = Url::parse("https://docs.example.test/start").unwrap();
        for (target, expected, follows) in [
            ("/next#section", "https://docs.example.test/next", true),
            (
                "https://www.docs.example.test/new",
                "https://www.docs.example.test/new",
                true,
            ),
            (
                "https://other.example.test/next",
                "https://other.example.test/next",
                false,
            ),
            (
                "http://docs.example.test/new",
                "http://docs.example.test/new",
                false,
            ),
        ] {
            let (next, same_site) = redirect_target(&start, target).unwrap();
            assert_eq!(next.as_str(), expected);
            assert_eq!(same_site, follows);
        }
        for target in [
            "http://127.0.0.1/",
            "https://user@docs.example.test/",
            "file:///fixture",
        ] {
            assert!(redirect_target(&start, target).is_err());
        }
    }

    #[test]
    fn downloads_are_bounded_text_or_inline_pdf() {
        let url = Url::parse("https://docs.example.test/paper.pdf").unwrap();
        assert!(matches!(
            media_type(Some("text/markdown; charset=utf-8"), &url),
            Ok(Media::Text)
        ));
        assert!(matches!(
            media_type(Some("application/octet-stream"), &url),
            Ok(Media::Pdf)
        ));
        assert!(media_type(Some("image/jpeg"), &url).is_err());
        let text = format!("{}次", "本".repeat(MAX_TEXT_CHARS));
        let page = decode(Media::Text, text.into_bytes(), &url).unwrap();
        let (chunk, next) = page.window(0).unwrap();
        assert!(matches!(chunk, PageWindow::Text(text) if text.chars().count() == MAX_TEXT_CHARS));
        assert_eq!(next, Some(MAX_TEXT_CHARS));
        assert!(matches!(
            page.window(MAX_TEXT_CHARS),
            Ok((PageWindow::Text("次"), None))
        ));
        assert!(page.window(MAX_TEXT_CHARS + 1).is_err());
        let Page::Pdf(pdf) = decode(Media::Pdf, b"%PDF-1.4\n".to_vec(), &url).unwrap() else {
            panic!("expected PDF")
        };
        assert_eq!(pdf.filename, "paper.pdf");
        assert_eq!(pdf.base64(), "JVBERi0xLjQK");
        assert!(decode(Media::Pdf, b"not a PDF".to_vec(), &url).is_err());
    }
}

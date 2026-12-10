use std::{
    borrow::Cow,
    string::FromUtf8Error,
    sync::atomic::{AtomicUsize, Ordering},
};

use rand::prelude::*;
use rand_regex::Regex;
use thiserror::Error;
use url::{ParseError, Url};

#[derive(Debug)]
pub enum UrlGenerator {
    Static(Url),
    MultiStatic(Vec<Url>),
    Sequential { urls: Vec<Url>, next: AtomicUsize },
    Dynamic(Regex),
}

#[derive(Error, Debug)]
pub enum UrlGeneratorError {
    #[error("{0}, generated url: {1}")]
    Parse(ParseError, String),
    #[error(transparent)]
    FromUtf8(#[from] FromUtf8Error),
    #[error("No valid URLs found")]
    NoURLs(),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl UrlGenerator {
    pub fn new_static(url: Url) -> Self {
        Self::Static(url)
    }

    pub fn new_multi_static(urls: Vec<Url>) -> Self {
        assert!(!urls.is_empty());
        Self::MultiStatic(urls)
    }

    pub fn new_sequential(urls: Vec<Url>) -> Result<Self, UrlGeneratorError> {
        if urls.is_empty() {
            return Err(UrlGeneratorError::NoURLs());
        }
        Ok(Self::Sequential {
            urls,
            next: AtomicUsize::new(0),
        })
    }

    /// Reserve a position in the sequence shared by all request workers.
    pub fn next_index(&self) -> usize {
        match self {
            Self::Sequential { next, .. } => next.fetch_add(1, Ordering::Relaxed),
            _ => 0,
        }
    }

    pub fn new_dynamic(regex: Regex) -> Self {
        Self::Dynamic(regex)
    }

    pub fn generate<R: Rng>(
        &self,
        rng: &mut R,
        index: usize,
    ) -> Result<Cow<'_, Url>, UrlGeneratorError> {
        match self {
            Self::Static(url) => Ok(Cow::Borrowed(url)),
            Self::MultiStatic(urls) => {
                if let Some(random_url) = urls.choose(rng) {
                    Ok(Cow::Borrowed(random_url))
                } else {
                    Err(UrlGeneratorError::NoURLs())
                }
            }
            Self::Sequential { urls, .. } => Ok(Cow::Borrowed(&urls[index % urls.len()])),
            Self::Dynamic(regex) => {
                let generated = Distribution::<Result<String, FromUtf8Error>>::sample(regex, rng)?;
                Ok(Cow::Owned(
                    Url::parse(generated.as_str())
                        .map_err(|e| UrlGeneratorError::Parse(e, generated))?,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::pcg64si::Pcg64Si;

    use super::*;
    use rand_regex::Regex as RandRegex;
    use regex::Regex;
    use std::net::Ipv4Addr;
    use url::{Host, Url};

    #[test]
    fn test_url_generator_static() {
        let url_generator = UrlGenerator::new_static(Url::parse("http://127.0.0.1/test").unwrap());
        let url = url_generator.generate(&mut rand::rng(), 0).unwrap();
        assert_eq!(url.host(), Some(Host::Ipv4(Ipv4Addr::new(127, 0, 0, 1))));
        assert_eq!(url.path(), "/test");
    }

    #[test]
    fn test_url_generator_multistatic() {
        let urls = [
            "http://127.0.0.1/a1",
            "http://127.0.0.1/b2",
            "http://127.0.0.1/c3",
        ];

        let url_generator =
            UrlGenerator::new_multi_static(urls.iter().map(|u| Url::parse(u).unwrap()).collect());

        for _ in 0..10 {
            let url = url_generator.generate(&mut rand::rng(), 0).unwrap();
            assert_eq!(url.host(), Some(Host::Ipv4(Ipv4Addr::new(127, 0, 0, 1))));
            assert!(urls.contains(&url.as_str()));
        }
    }

    #[test]
    fn test_url_generator_sequential() {
        let urls = ["/third", "/first", "/second"]
            .map(|path| Url::parse(&format!("http://127.0.0.1{path}")).unwrap());
        let url_generator = UrlGenerator::new_sequential(urls.to_vec()).unwrap();
        let mut rng = Pcg64Si::seed_from_u64(0);
        let mut initial_rng = rng;

        for expected in urls.iter().cycle().take(5) {
            let index = url_generator.next_index();
            assert_eq!(
                url_generator.generate(&mut rng, index).unwrap().as_ref(),
                expected
            );
            // Reconstructing a request for a redirect or for SQLite leaves the cursor alone.
            assert_eq!(
                url_generator.generate(&mut rng, index).unwrap().as_ref(),
                expected
            );
        }
        assert_eq!(rng.next_u64(), initial_rng.next_u64());
    }

    #[test]
    fn test_url_generator_dynamic() {
        let path_regex = "/[a-z][a-z][0-9]";
        let url_generator = UrlGenerator::new_dynamic(
            RandRegex::compile(&format!(r"http://127\.0\.0\.1{path_regex}"), 4).unwrap(),
        );
        let url = url_generator.generate(&mut rand::rng(), 0).unwrap();
        assert_eq!(url.host(), Some(Host::Ipv4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(
            Regex::new(path_regex)
                .unwrap()
                .captures(url.path())
                .is_some()
        );
    }

    #[test]
    fn test_url_generator_dynamic_consistency() {
        let url_generator = UrlGenerator::new_dynamic(
            RandRegex::compile(r"http://127\.0\.0\.1/[a-z][a-z][0-9]", 4).unwrap(),
        );

        for _ in 0..100 {
            let rng: Pcg64Si = SeedableRng::from_rng(&mut rand::rng());

            assert_eq!(
                url_generator.generate(&mut rng.clone(), 0).unwrap(),
                url_generator.generate(&mut rng.clone(), 0).unwrap()
            );
        }
    }

    #[test]
    fn test_url_generator_multi_consistency() {
        let urls = [
            "http://example.com/a1",
            "http://example.com/a2",
            "http://example.com/a3",
            "http://example.com/a4",
            "http://example.com/a5",
        ];
        let url_generator =
            UrlGenerator::new_multi_static(urls.iter().map(|u| Url::parse(u).unwrap()).collect());

        for _ in 0..100 {
            let rng: Pcg64Si = SeedableRng::from_rng(&mut rand::rng());

            assert_eq!(
                url_generator.generate(&mut rng.clone(), 0).unwrap(),
                url_generator.generate(&mut rng.clone(), 0).unwrap()
            );
        }
    }
}

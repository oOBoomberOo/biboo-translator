//! HTTP clients for the local services. Every request goes to `http://127.0.0.1`, so
//! reqwest is built without TLS. One builder for all clients keeps it that way: an
//! earlier crate that enabled reqwest's `rustls-no-provider` made every separately built
//! client panic.

use std::time::Duration;

pub fn client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .expect("http client")
}

/// For login forms, whose answer is the redirect itself.
pub fn client_no_redirects(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("http client")
}

#[cfg(test)]
mod tests {
    #[test]
    fn building_a_client_does_not_panic() {
        let _ = super::client(std::time::Duration::from_secs(1));
    }
}

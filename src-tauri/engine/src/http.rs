// Copyright © 2026 Wayne Davies. Free software under the GNU General Public License, version 3 or later.
// See LICENSE for the full text.
// SPDX-License-Identifier: GPL-3.0-or-later

//! The HTTPS client for buckets and for setting them up. It uses the system's TLS and the
//! certificates the system trusts, so a proxy or a company root certificate that the computer
//! trusts is trusted here too. An error status comes back as an answer, for the caller to read.

use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport};
use ureq::{Agent, Error};

/// How long a connection may go without a byte moving. ureq's own limits are on a whole upload or
/// download, which a big file over a slow line would pass while still getting on fine.
const STALL: Duration = Duration::from_secs(120);

/// `overall` limits each request from start to finish. Without redirects, a redirect is an answer too.
pub fn agent(overall: Option<Duration>, redirects: bool) -> Agent {
    agent_with(overall, redirects, STALL)
}

fn agent_with(overall: Option<Duration>, redirects: bool, stall: Duration) -> Agent {
    let config = Agent::config_builder()
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .http_status_as_error(false)
        .max_redirects(if redirects { 5 } else { 0 })
        .max_redirects_will_error(false)
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(overall)
        .build();
    Agent::with_parts(config, ().chain(DefaultConnector::default()).chain(StallLimit(stall)), DefaultResolver::default())
}

#[derive(Debug)]
struct StallLimit(Duration);

impl<In: Transport> Connector<In> for StallLimit {
    type Out = Limited<In>;

    fn connect(&self, _: &ConnectionDetails, chained: Option<In>) -> Result<Option<Limited<In>>, Error> {
        Ok(chained.map(|inner| Limited { inner, stall: self.0 }))
    }
}

/// A connection whose every wait is cut to `stall`.
#[derive(Debug)]
struct Limited<T> {
    inner: T,
    stall: Duration,
}

impl<T> Limited<T> {
    fn cut(&self, mut t: NextTimeout) -> NextTimeout {
        t.after = t.after.min(self.stall.into());
        t
    }
}

impl<T: Transport> Transport for Limited<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let t = self.cut(timeout);
        self.inner.transmit_output(amount, t)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let t = self.cut(timeout);
        self.inner.await_input(t)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::sleep;

    /// Answers one request with 5 bytes, `gap` apart, having promised `promised`.
    fn server(status: &'static str, promised: usize, gap: Duration) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let _ = c.read(&mut [0; 4096]);
            let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Length: {promised}\r\n\r\n");
            for _ in 0..5 {
                sleep(gap);
                let _ = c.write_all(b"x");
            }
            sleep(Duration::from_secs(5));
        });
        url
    }

    #[test]
    fn a_slow_download_finishes_and_a_stalled_one_fails() {
        let a = agent_with(None, false, Duration::from_millis(600));
        // Slower in all than the limit, but never still for that long.
        let r = a.get(server("200 OK", 5, Duration::from_millis(200))).call().unwrap();
        assert_eq!(r.into_body().read_to_string().unwrap(), "xxxxx");
        let r = a.get(server("200 OK", 6, Duration::ZERO)).call().unwrap();
        assert!(r.into_body().read_to_string().is_err());
    }

    #[test]
    fn error_statuses_and_redirects_are_answers() {
        let a = agent(None, false);
        for (status, code) in [("404 Not Found", 404), ("301 Moved", 301), ("503 Slow", 503)] {
            assert_eq!(a.get(server(status, 5, Duration::ZERO)).call().unwrap().status().as_u16(), code);
        }
    }
}

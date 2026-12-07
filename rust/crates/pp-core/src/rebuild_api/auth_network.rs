use anyhow::Result;
use pp_api::auth::{SmtpConnector, SmtpTlsConfig};
use pp_net::{
    network::{CheckedDns, Policy, checked_client, connect_checked, smtp_tls_config},
    outbound::{Resolver, SystemResolver},
};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::net::TcpStream;

const OAUTH_MSG: &str = "OAuth provider targets a non-public address";
const UPDATE_MSG: &str = "Update check targets a non-public address";

fn checked_https_client(
    resolver: Arc<dyn Resolver>,
    refusal: &'static str,
    secs: u64,
    agent: &'static str,
) -> Result<reqwest::Client> {
    let dns = CheckedDns::new(resolver, Policy::Public, refusal);
    Ok(checked_client(dns)?
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(secs))
        .user_agent(agent)
        .build()?)
}

fn checked_oauth_client_with(r: Arc<dyn Resolver>) -> Result<reqwest::Client> {
    checked_https_client(r, OAUTH_MSG, 15, "PrintPartner-Auth/0.1")
}

pub fn checked_oauth_client() -> Result<reqwest::Client> {
    checked_oauth_client_with(Arc::new(SystemResolver))
}

fn checked_update_client_with(r: Arc<dyn Resolver>) -> Result<reqwest::Client> {
    checked_https_client(r, UPDATE_MSG, 30, "PrintPartner-UpdateCheck")
}

pub fn checked_update_client() -> Result<reqwest::Client> {
    checked_update_client_with(Arc::new(SystemResolver))
}

#[derive(Clone)]
pub struct CoreSmtpConnector(Arc<dyn Resolver>, Policy, Arc<SmtpTlsConfig>);

impl CoreSmtpConnector {
    fn with_resolver(r: Arc<dyn Resolver>, p: Policy) -> Result<Self> {
        Ok(Self(r, p, Arc::new(smtp_tls_config(vec![])?)))
    }

    pub fn public() -> Result<Self> {
        Self::with_resolver(Arc::new(SystemResolver), Policy::Public)
    }
}

impl SmtpConnector for CoreSmtpConnector {
    fn connect<'a>(
        &'a self,
        h: &'a str,
        p: u16,
    ) -> Pin<Box<dyn Future<Output = Result<TcpStream>> + Send + 'a>> {
        let (r, pol) = (Arc::clone(&self.0), self.1);
        let msg = "SMTP host targets a non-public address";
        Box::pin(async move { connect_checked(&*r, pol, h, p, msg).await })
    }
    fn tls_config(&self) -> Arc<SmtpTlsConfig> {
        Arc::clone(&self.2)
    }
}

pub fn public_smtp_connector() -> Result<Arc<dyn SmtpConnector>> {
    Ok(Arc::new(CoreSmtpConnector::public()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pp_api::auth::{Delivery, ResetMailer, SmtpConfig, SmtpSecurity};
    use std::net::IpAddr;

    struct FixedResolver(Vec<IpAddr>);
    impl Resolver for FixedResolver {
        fn resolve(&self, _host: String) -> pp_net::outbound::Resolution {
            let addrs = self.0.clone();
            Box::pin(async move { Ok(addrs) })
        }
    }

    #[tokio::test]
    async fn core_checked_clients_and_smtp_connector_refuse_non_public_targets_without_dialing() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let conn: Arc<dyn SmtpConnector> = public_smtp_connector().unwrap();
        assert!(conn.tls_config().alpn_protocols.is_empty());
        assert!(checked_oauth_client().is_ok());

        let nonpublic =
            "127.0.0.1 ::1 10.0.0.1 192.168.1.1 169.254.169.254 100.64.0.1 ::ffff:127.0.0.1";
        let mut answers: Vec<Vec<IpAddr>> = Vec::new();
        for s in nonpublic.split(' ') {
            answers.push(vec![s.parse().unwrap()]);
        }
        let p = |s: &str| s.parse().unwrap();
        answers.extend([vec![p("140.82.112.6"), p("192.168.1.1")], vec![]]);

        let send = |host: &str, c| {
            let cfg = SmtpConfig {
                security: SmtpSecurity::StartTls,
                host: host.into(),
                port,
                from: "a@b.c".into(),
                credentials: None,
            };
            let m = ResetMailer::with_connector(cfg, c).unwrap();
            async move { m.deliver("u@e.test", "https://e.test/r?t=1").await }
        };
        let fail = Delivery::FailedOrUnknown;
        for ips in answers {
            let r = Arc::new(FixedResolver(ips));
            let c1 = checked_oauth_client_with(r.clone()).unwrap();
            let c2 = checked_update_client_with(r.clone()).unwrap();
            let u = format!("https://nonpublic.example.test:{port}/x");
            assert!(c1.get(&u).send().await.is_err() && c2.get(&u).send().await.is_err());
            let sc = Arc::new(CoreSmtpConnector::with_resolver(r, Policy::Public).unwrap());
            assert_eq!(send("smtp.example.test", sc).await, fail);
        }
        for host in nonpublic.split(' ') {
            assert_eq!(send(host, conn.clone()).await, fail);
        }
        assert!(conn.connect("[::1]", port).await.is_err());

        let t = tokio::time::timeout(Duration::from_millis(150), l.accept());
        assert!(t.await.is_err());
    }
}

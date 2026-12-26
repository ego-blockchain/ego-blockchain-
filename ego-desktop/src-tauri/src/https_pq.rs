use axum::extract::ConnectInfo;
use axum::Router;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer};
use rustls::ServerConfig;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
struct Spawn;

impl<F> hyper::rt::Executor<F> for Spawn
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, fut: F) {
        tokio::spawn(fut);
    }
}

fn classical() -> rustls::crypto::CryptoProvider {
    let mut p = rustls::crypto::ring::default_provider();
    p.kx_groups.sort_by_key(|g| g.name() != rustls::NamedGroup::X25519);
    p
}

pub fn provider() -> rustls::crypto::CryptoProvider {
    let mut p = classical();
    p.kx_groups.insert(0, &libp2p::tls::X25519_MLKEM768);
    p
}

fn builder() -> rustls::ConfigBuilder<ServerConfig, rustls::WantsVerifier> {
    ServerConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.2 and 1.3")
}

fn alpn(mut cfg: ServerConfig) -> ServerConfig {
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    cfg
}

pub fn private_key(key_pem: &str) -> Option<PrivateKeyDer<'static>> {
    let mut r = key_pem.as_bytes();
    if let Some(k) = rustls_pemfile::pkcs8_private_keys(&mut r).ok().and_then(|v| v.into_iter().next()) {
        return Some(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(k)));
    }
    let mut r = key_pem.as_bytes();
    if let Some(k) = rustls_pemfile::ec_private_keys(&mut r).ok().and_then(|v| v.into_iter().next()) {
        return Some(PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(k)));
    }
    let mut r = key_pem.as_bytes();
    rustls_pemfile::rsa_private_keys(&mut r)
        .ok()
        .and_then(|v| v.into_iter().next())
        .map(|k| PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(k)))
}

pub fn config_from_pem(cert_pem: &str, key_pem: &str) -> Result<Arc<ServerConfig>, String> {
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_pem.as_bytes())
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(CertificateDer::from)
        .collect();
    if certs.is_empty() {
        return Err("no certificate in the PEM".into());
    }
    let key = private_key(key_pem).ok_or("no private key in the PEM")?;
    let cfg = builder().with_no_client_auth().with_single_cert(certs, key).map_err(|e| e.to_string())?;
    Ok(Arc::new(alpn(cfg)))
}

pub fn config_with_resolver(resolver: Arc<dyn rustls::server::ResolvesServerCert>) -> Arc<ServerConfig> {
    Arc::new(alpn(builder().with_no_client_auth().with_cert_resolver(resolver)))
}

pub async fn serve(listener: std::net::TcpListener, config: Arc<ServerConfig>, app: Router) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::Interrupted) => continue,
            Err(e) => {
                tracing::debug!("[https] accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await else { return };
            let svc = tower::ServiceExt::map_request(app, move |mut req: axum::http::Request<hyper::Body>| {
                req.extensions_mut().insert(ConnectInfo(peer));
                req
            });
            let _ = hyper::server::conn::Http::new()
                .with_executor(Spawn)
                .serve_connection(tls, svc)
                .with_upgrades()
                .await;
        });
    }
}

pub async fn bind_and_serve(addr: SocketAddr, config: Arc<ServerConfig>, app: Router) -> std::io::Result<()> {
    serve(std::net::TcpListener::bind(addr)?, config, app).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hybrid_comes_first_and_x25519_stays() {
        let names: Vec<_> = provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(names[0], rustls::NamedGroup::X25519MLKEM768);
        assert_eq!(names[1], rustls::NamedGroup::X25519);
    }

    #[test]
    fn a_generated_certificate_loads() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cfg = config_from_pem(&cert.serialize_pem().unwrap(), &cert.serialize_private_key_pem()).unwrap();
        assert_eq!(cfg.alpn_protocols, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
    }

    #[tokio::test]
    async fn reqwest_uses_the_installed_provider_against_a_self_signed_gateway() {
        let _ = rustls::crypto::CryptoProvider::install_default(provider());
        let active = rustls::crypto::CryptoProvider::get_default().unwrap();
        assert_eq!(active.kx_groups[0].name(), rustls::NamedGroup::X25519MLKEM768);

        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cfg = config_from_pem(&cert.serialize_pem().unwrap(), &cert.serialize_private_key_pem()).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route("/health", axum::routing::get(|| async { "ok" }));
        tokio::spawn(serve(listener, cfg, app));

        let client = reqwest::Client::builder().danger_accept_invalid_certs(true).build().unwrap();
        let text = client.get(format!("https://{addr}/health")).send().await.unwrap().text().await.unwrap();
        assert_eq!(text, "ok");
    }

    #[tokio::test]
    async fn a_client_gets_the_hybrid_over_a_real_socket() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der = cert.serialize_der().unwrap();
        let cfg = config_from_pem(&cert.serialize_pem().unwrap(), &cert.serialize_private_key_pem()).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/",
            axum::routing::get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        );
        tokio::spawn(serve(listener, cfg, app));

        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(cert_der)).unwrap();
        let client_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client_cfg));
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut tls = connector.connect(rustls::pki_types::ServerName::try_from("localhost").unwrap(), tcp).await.unwrap();
        assert_eq!(tls.get_ref().1.negotiated_key_exchange_group().map(|g| g.name()), Some(rustls::NamedGroup::X25519MLKEM768));

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tls.write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n").await.unwrap();
        let mut out = Vec::new();
        tls.read_to_end(&mut out).await.ok();
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(text.ends_with("127.0.0.1"), "{text}");

        let plain = rustls::ClientConfig::builder_with_provider(Arc::new(classical()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates({
                let mut r = rustls::RootCertStore::empty();
                r.add(CertificateDer::from(cert.serialize_der().unwrap())).unwrap();
                r
            })
            .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let old = tokio_rustls::TlsConnector::from(Arc::new(plain))
            .connect(rustls::pki_types::ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();
        let group = old.get_ref().1.negotiated_key_exchange_group().map(|g| g.name());
        assert!(matches!(group, Some(rustls::NamedGroup::X25519 | rustls::NamedGroup::secp384r1)), "{group:?}");
    }
}

use anyhow::Context;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use std::fs;
use std::sync::Arc;
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// rustls 0.23.48 起 ring 默认 provider 被标为弃用（无后量子算法），
/// 但 ring 仍是本项目选用的加密后端，目前没有替代构造函数。
#[allow(deprecated)]
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn install_crypto_provider() {
    let _ = (*crypto_provider()).clone().install_default();
}

pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
}

impl Identity {
    pub fn load_or_create() -> anyhow::Result<Self> {
        let dir = crate::config::Config::data_dir()?;
        fs::create_dir_all(&dir)?;
        let cert_path = dir.join("cert.der");
        let key_path = dir.join("key.der");
        if cert_path.exists() && key_path.exists() {
            let cert_der = fs::read(&cert_path)?;
            let key_der = fs::read(&key_path)?;
            // 旧版本写出的私钥所有用户可读，这里一并收紧
            restrict_to_owner(&key_path)?;
            return Ok(Self {
                fingerprint: fingerprint_of(&cert_der),
                cert_der,
                key_der,
            });
        }
        let mut params = CertificateParams::new(vec!["deskcross.local".into()])?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, "DeskCross");
        params.distinguished_name = dn;
        let key = KeyPair::generate()?;
        let cert = params.self_signed(&key)?;
        let cert_der = cert.der().to_vec();
        let key_der = key.serialize_der();
        fs::write(&cert_path, &cert_der)?;
        fs::write(&key_path, &key_der)?;
        restrict_to_owner(&key_path)?;
        Ok(Self {
            fingerprint: fingerprint_of(&cert_der),
            cert_der,
            key_der,
        })
    }

    pub fn acceptor(&self) -> anyhow::Result<TlsAcceptor> {
        let cert = CertificateDer::from(self.cert_der.clone());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()));
        let mut cfg = rustls::ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .context("unsupported TLS protocol versions")?
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .context("invalid local certificate")?;
        cfg.alpn_protocols = vec![b"deskcross/1".to_vec()];
        Ok(TlsAcceptor::from(Arc::new(cfg)))
    }

    pub fn connector() -> anyhow::Result<TlsConnector> {
        let mut cfg = rustls::ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .context("unsupported TLS protocol versions")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCert))
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"deskcross/1".to_vec()];
        Ok(TlsConnector::from(Arc::new(cfg)))
    }
}

/// 私钥只允许当前用户读写；Windows 的用户目录默认已经隔离。
fn restrict_to_owner(path: &std::path::Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub fn fingerprint_of(cert_der: &[u8]) -> String {
    let digest = Sha256::digest(cert_der);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug)]
struct AcceptAnyCert;

impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

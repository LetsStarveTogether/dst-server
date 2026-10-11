use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
        server::WebPkiClientVerifier,
    },
};

#[derive(Clone, Debug, clap::Args)]
pub struct Credentials {
    #[arg(
        long,
        help = "Dedicated CA for clients authorized to use this listener"
    )]
    pub ca: PathBuf,
    /// PEM-encoded certificate chain.
    #[arg(long)]
    pub cert: PathBuf,
    /// PEM-encoded private key.
    #[arg(long)]
    pub key: PathBuf,
}

impl Credentials {
    fn roots(&self) -> Result<RootCertStore> {
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_file_iter(&self.ca).context("open remote CA file")? {
            roots.add(cert?).context("invalid remote CA certificate")?;
        }
        ensure!(!roots.is_empty(), "remote CA file contains no certificates");
        Ok(roots)
    }

    fn identity(&self) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
        let chain = CertificateDer::pem_file_iter(&self.cert)
            .context("open remote certificate file")?
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(!chain.is_empty(), "remote certificate chain is empty");
        let key = PrivateKeyDer::from_pem_file(&self.key).context("load remote private key")?;
        Ok((chain, key))
    }

    pub(super) fn connector(&self) -> Result<TlsConnector> {
        let (chain, key) = self.identity()?;
        let mut config =
            ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(self.roots()?)
                .with_client_auth_cert(chain, key)?;
        config.enable_early_data = false;
        Ok(TlsConnector::from(Arc::new(config)))
    }

    pub(super) fn acceptor(&self) -> Result<TlsAcceptor> {
        let (chain, key) = self.identity()?;
        let provider = Arc::new(aws_lc_rs::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(self.roots()?), provider.clone())
                .build()?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)?;
        config.max_early_data_size = 0;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

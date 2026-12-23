use anyhow::{Result, ensure};
use openssl::{
    asn1::{Asn1Integer, Asn1Time},
    bn::BigNum,
    hash::MessageDigest,
    nid::Nid,
    pkey::{PKey, Private},
    rsa::Rsa,
    sha::Sha256,
    ssl::{Ssl, SslContext, SslMethod, SslVerifyMode, SslVersion},
    x509::{X509, X509NameBuilder, X509Ref},
};
use std::{fs, path::Path};
use uuid::Uuid;

pub struct Identity {
    pub id: String,
    pub cert: X509,
    tls: SslContext,
}

fn generate() -> Result<(X509, PKey<Private>)> {
    let id = Uuid::new_v4().simple().to_string();
    let key = PKey::from_rsa(Rsa::generate(2048)?)?;
    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_text("O", "KDE")?;
    name.append_entry_by_text("OU", "KDE Connect")?;
    name.append_entry_by_text("CN", &id)?;
    let name = name.build();
    let mut cert = X509::builder()?;
    cert.set_version(2)?;
    let serial = Asn1Integer::from_bn(BigNum::from_hex_str(&id)?.as_ref())?;
    cert.set_serial_number(&serial)?;
    cert.set_subject_name(&name)?;
    cert.set_issuer_name(&name)?;
    cert.set_pubkey(&key)?;
    cert.set_not_before(Asn1Time::from_unix(0)?.as_ref())?;
    cert.set_not_after(Asn1Time::days_from_now(3650)?.as_ref())?;
    cert.sign(&key, MessageDigest::sha256())?;
    Ok((cert.build(), key))
}

fn common_name(cert: &X509Ref) -> Result<String> {
    let mut names = cert.subject_name().entries_by_nid(Nid::COMMONNAME);
    let name = names
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing certificate CN"))?;
    ensure!(names.next().is_none(), "multiple certificate CNs");
    Ok(name.data().to_string()?)
}

impl Identity {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("identity.pem");
        let (cert, key) = if path.try_exists()? {
            let bytes = fs::read(path)?;
            (X509::from_pem(&bytes)?, PKey::private_key_from_pem(&bytes)?)
        } else {
            let (cert, key) = generate()?;
            super::save(
                &path,
                &[cert.to_pem()?, key.private_key_to_pem_pkcs8()?].concat(),
            )?;
            (cert, key)
        };
        let mut tls = SslContext::builder(SslMethod::tls())?;
        tls.set_min_proto_version(Some(SslVersion::TLS1_2))?;
        tls.set_certificate(&cert)?;
        tls.set_private_key(&key)?;
        tls.check_private_key()?;
        Ok(Self {
            id: common_name(&cert)?,
            cert,
            tls: tls.build(),
        })
    }

    pub fn session(&self, id: String, pin: Option<Vec<u8>>) -> Result<Ssl> {
        let mut tls = Ssl::new(&self.tls)?;
        // KDE Connect uses self-signed leaf certificates. OpenSSL checks the
        // handshake signatures. Pairing replaces CA trust with a DER pin.
        tls.set_verify_callback(
            SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT,
            move |_, ctx| {
                let Some(cert) = ctx.current_cert() else {
                    return false;
                };
                ctx.error_depth() == 0
                    && common_name(cert).is_ok_and(|cn| cn == id)
                    && pin
                        .as_ref()
                        .is_none_or(|p| cert.to_der().is_ok_and(|d| d == *p))
            },
        );
        Ok(tls)
    }
}

pub fn code(local: &X509, remote: &X509, timestamp: Option<u64>) -> Result<String> {
    let mut keys = [
        local.public_key()?.public_key_to_der()?,
        remote.public_key()?.public_key_to_der()?,
    ];
    keys.sort();
    let mut hash = Sha256::new();
    for key in keys.iter().rev() {
        hash.update(key);
    }
    if let Some(ts) = timestamp {
        hash.update(ts.to_string().as_bytes());
    }
    Ok(hash.finish()[..4]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect())
}

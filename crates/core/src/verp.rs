//! VERP (variable envelope return path).
//!
//! The per-recipient bounce address `list-bounces+local=domain@host` Mailman
//! uses so an unrecognizable bounce still names the recipient it concerns.
//! Format and delimiter come from `[mta] verp_format` / `verp_delimiter`
//! (Mailman's defaults).
//!
//! This server signs the addresses it sends from (`PLAN.md` §5.2): a MAC
//! over the list and the recipient follows the encoded recipient,
//! `list-bounces+local=domain=MAC@host`, so a bounce to it is known to
//! concern a delivery this site made, while a bare address (Mailman's, or
//! one sent before signing) still names its recipient unauthenticated.

use crate::{Error, ListId, Result};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

/// Mailman's default `verp_format`.
pub const DEFAULT_FORMAT: &str = "{bounces}+{local}={domain}";
/// The pseudo local part a bounce probe is addressed with: the probe token
/// takes the domain's place, so `list-bounces+probe=TOKEN@host` matches
/// the same MTA routes as any VERP bounce.
pub const PROBE_LOCAL: &str = "probe";

/// The placeholders `verp_format` must contain.
const BOUNCES: &str = "{bounces}";
const LOCAL: &str = "{local}";
const DOMAIN: &str = "{domain}";
const PLACEHOLDERS: [&str; 3] = [BOUNCES, LOCAL, DOMAIN];

/// Validate `[mta] verp_format` and `verp_delimiter`.
/// # Errors
/// Returns a validation error for a format missing a placeholder, or a
/// delimiter that is not one printable ASCII character allowed in a local
/// part, or that the format does not use.
pub fn validate(format: &str, delimiter: &str) -> Result<()> {
    for placeholder in PLACEHOLDERS {
        if !format.contains(placeholder) {
            return Err(Error::Validation(format!(
                "mta.verp_format must contain {placeholder}"
            )));
        }
    }
    let ok = delimiter.len() == 1
        && delimiter
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"@<>()[]\\,;:\"".contains(&b));
    if !ok {
        return Err(Error::Validation(
            "mta.verp_delimiter must be one printable ASCII character".into(),
        ));
    }
    if !format.contains(delimiter) {
        return Err(Error::Validation(
            "mta.verp_format must use mta.verp_delimiter".into(),
        ));
    }
    if format.contains(['@', ' ', '\r', '\n']) {
        return Err(Error::Validation(
            "mta.verp_format is a local part: no @, spaces or line breaks".into(),
        ));
    }
    Ok(())
}

/// The envelope sender for `recipient`'s copy of a post to `list`, or
/// `None` when the recipient cannot be encoded reversibly (a local part
/// carrying `=`, or no `@`).
#[must_use]
pub fn encode(format: &str, list: &ListId, recipient: &str) -> Option<String> {
    let (local, domain) = recipient.rsplit_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || local.contains(['=', '@'])
        || recipient
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let bounces = format!("{}-bounces", list.list_name());
    let encoded = format
        .replace(BOUNCES, &bounces)
        .replace(LOCAL, local)
        .replace(DOMAIN, domain);
    Some(format!("{encoded}@{}", list.mail_host()))
}

/// How many hexadecimal digits of the MAC an address carries (64 bits).
pub const TAG_DIGITS: usize = 16;

const MAC_DOMAIN: &[u8] = b"listmngr/verp/v1\0";

/// The key VERP addresses are signed with; the key material is never printed.
#[derive(Clone)]
pub struct Signer {
    key: Hmac<Sha256>,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VerpSigner([REDACTED])")
    }
}

impl Signer {
    /// # Errors
    /// Returns a validation error for a key shorter than 16 bytes.
    pub fn new(key: &[u8]) -> Result<Self> {
        if key.len() < 16 {
            return Err(Error::Validation("VERP key too short".into()));
        }
        Ok(Self {
            key: Hmac::<Sha256>::new_from_slice(key)
                .map_err(|_| Error::Validation("invalid VERP key".into()))?,
        })
    }

    /// The tag for `recipient` of `list`: lowercase, as an MTA may fold the
    /// local part it routes, over the lowercase recipient for the same reason.
    fn tag(&self, list: &ListId, recipient: &str) -> String {
        let mut mac = self.key.clone();
        mac.update(MAC_DOMAIN);
        for value in [list.as_str(), &recipient.to_ascii_lowercase()] {
            mac.update(&(value.len() as u64).to_be_bytes());
            mac.update(value.as_bytes());
        }
        let digest = mac.finalize().into_bytes();
        crate::hex::lower(&digest[..TAG_DIGITS / 2])
    }

    /// Whether `tag` is this site's MAC for `recipient` of `list` (any case).
    #[must_use]
    pub fn verify(&self, list: &ListId, recipient: &str, tag: &str) -> bool {
        tag.len() == TAG_DIGITS
            && bool::from(
                self.tag(list, recipient)
                    .as_bytes()
                    .ct_eq(tag.to_ascii_lowercase().as_bytes()),
            )
    }
}

/// [`encode`] with this site's MAC after the encoded recipient:
/// `dev-bounces+alice=example.com=0123456789abcdef@example.com`.
#[must_use]
pub fn encode_signed(
    format: &str,
    list: &ListId,
    recipient: &str,
    signer: &Signer,
) -> Option<String> {
    let address = encode(format, list, recipient)?;
    let (local, host) = address.rsplit_once('@')?;
    Some(format!("{local}={}@{host}", signer.tag(list, recipient)))
}

/// What a VERP local part names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    /// The list's bounces local part, `dev-bounces`.
    pub bounces: String,
    /// The recipient the address was sent for.
    pub recipient: String,
    /// The MAC the address carries, when it is a signed one; checking it is
    /// [`Signer::verify`]'s job.
    pub tag: Option<String>,
}

/// The recipient a VERP local part names, with its bounces local part and,
/// for a signed address, its MAC.
///
/// `dev-bounces+alice=example.com` → (`dev-bounces`, `alice@example.com`).
/// Mailman's regexp: the bounces part ends at the first delimiter, the
/// local part at the last `=`. A signed address has one more `=` field, of
/// [`TAG_DIGITS`] hexadecimal digits; [`encode`] never writes a local part
/// with `=`, so the two forms cannot be confused.
#[must_use]
pub fn decode(local_part: &str, delimiter: &str) -> Option<Decoded> {
    let (bounces, rest) = local_part.split_once(delimiter)?;
    let (rest, tag) = match rest.rsplit_once('=') {
        Some((head, last))
            if head.contains('=')
                && last.len() == TAG_DIGITS
                && last.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            (head, Some(last.to_owned()))
        }
        _ => (rest, None),
    };
    let (local, domain) = rest.rsplit_once('=')?;
    if bounces.is_empty()
        || local.is_empty()
        || domain.is_empty()
        || domain.contains(['=', '@'])
        || !bounces.ends_with("-bounces")
    {
        return None;
    }
    Some(Decoded {
        bounces: bounces.to_owned(),
        recipient: format!("{local}@{domain}"),
        tag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: &str = "{bounces}+{local}={domain}";

    #[test]
    fn mailman_defaults_round_trip() {
        let list: ListId = "dev.example.invalid".parse().unwrap();
        let sender = encode(FORMAT, &list, "alice+tag@example.com").unwrap();
        assert_eq!(sender, "dev-bounces+alice+tag=example.com@example.invalid");
        let local = sender.split('@').next().unwrap();
        assert_eq!(
            decode(local, "+"),
            Some(Decoded {
                bounces: "dev-bounces".into(),
                recipient: "alice+tag@example.com".into(),
                tag: None,
            })
        );
        assert_eq!(
            encode(FORMAT, &list, "a=b@example.com"),
            None,
            "= cannot round trip"
        );
        assert_eq!(encode(FORMAT, &list, "nobody"), None);
        assert_eq!(decode("dev-bounces", "+"), None);
        assert_eq!(decode("dev-request+alice=example.com", "+"), None);
        assert_eq!(decode("dev-bounces+alice", "+"), None);
    }

    /// The address this server sends from carries a MAC over the list and
    /// the recipient; only the site key makes it, the MTA's case folding
    /// does not break it, and an unsigned address still decodes (audit F-07).
    #[test]
    fn a_signed_address_carries_a_mac_only_this_site_can_make() {
        let list: ListId = "dev.example.com".parse().unwrap();
        let signer = Signer::new(&[7; 32]).unwrap();
        let other = Signer::new(&[8; 32]).unwrap();
        let sender = encode_signed(FORMAT, &list, "Alice@Example.com", &signer).unwrap();
        let (local, host) = sender.rsplit_once('@').unwrap();
        assert_eq!(host, "example.com");
        // The intake folds the local part to lowercase before decoding.
        let decoded = decode(&local.to_ascii_lowercase(), "+").unwrap();
        assert_eq!(decoded.bounces, "dev-bounces");
        assert_eq!(decoded.recipient, "alice@example.com");
        let tag = decoded.tag.unwrap();
        assert_eq!(tag.len(), 16);
        assert!(signer.verify(&list, &decoded.recipient, &tag));
        assert!(signer.verify(&list, "ALICE@example.com", &tag.to_ascii_uppercase()));
        assert!(!other.verify(&list, &decoded.recipient, &tag));
        assert!(!signer.verify(
            &"ops.example.com".parse().unwrap(),
            &decoded.recipient,
            &tag
        ));
        assert!(!signer.verify(&list, "bob@example.com", &tag));
        assert!(!signer.verify(&list, &decoded.recipient, &tag[..15]));
        assert_eq!(
            decode("dev-bounces+alice=example.com", "+"),
            Some(Decoded {
                bounces: "dev-bounces".into(),
                recipient: "alice@example.com".into(),
                tag: None,
            }),
            "an address sent before signing still names its recipient"
        );
        assert!(format!("{signer:?}").contains("REDACTED"));
    }

    #[test]
    fn configuration_is_validated() {
        assert!(validate(FORMAT, "+").is_ok());
        assert!(validate("{bounces}-{local}={domain}", "-").is_ok());
        assert!(validate("{bounces}+{local}", "+").is_err());
        assert!(validate(FORMAT, "++").is_err());
        assert!(validate(FORMAT, "@").is_err());
        assert!(
            validate(FORMAT, "-").is_err(),
            "delimiter unused by the format"
        );
        assert!(validate("{bounces}+{local}={domain}@x", "+").is_err());
    }
}

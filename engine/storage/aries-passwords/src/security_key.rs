//! USB security keys (FIDO2 / CTAP2 over HID) through the `ctap-hid-fido2`
//! crate (MIT). Compiled only with the `usb-keys` feature; without it every
//! call answers `PasswordError::Unavailable`, so callers never need cfgs.
//!
//! The key does the signing and holds the private key. The client data JSON
//! is passed to the library as the "challenge", which hashes it with SHA-256,
//! so the hash the key signs equals SHA-256(clientDataJSON) as WebAuthn needs.
//! Attestation is always reported as `none`; a site never sees the key's
//! certificate.

use crate::PasswordError;
use crate::passkey::Asserted;

/// A credential made by a security key.
pub struct KeyCreated {
    pub credential_id: Vec<u8>,
    pub auth_data: Vec<u8>,
    /// `{"fmt": "none", "attStmt": {}, "authData": ...}` as CBOR.
    pub attestation_object: Vec<u8>,
    /// SubjectPublicKeyInfo DER when the key made an ES256 credential.
    pub public_key_spki: Option<Vec<u8>>,
}

/// True when the feature is built in and a FIDO key is plugged in.
pub fn available() -> bool {
    imp::available()
}

/// Registers a credential on the plugged-in key. `pin` is the key's PIN when
/// it has one set; the key also asks the user to touch it.
pub fn make_credential(
    rp_id: &str,
    client_data_json: &[u8],
    user_handle: &[u8],
    user_name: &str,
    display_name: &str,
    pin: Option<&str>,
    resident: bool,
    exclude: &[Vec<u8>],
) -> Result<KeyCreated, PasswordError> {
    imp::make_credential(rp_id, client_data_json, user_handle, user_name, display_name, pin, resident, exclude)
}

/// Signs an assertion on the plugged-in key. An empty `allow` list asks for a
/// discoverable credential.
pub fn get_assertion(
    rp_id: &str,
    client_data_json: &[u8],
    allow: &[Vec<u8>],
    pin: Option<&str>,
) -> Result<Asserted, PasswordError> {
    imp::get_assertion(rp_id, client_data_json, allow, pin)
}

#[cfg(not(feature = "usb-keys"))]
mod imp {
    use super::*;

    fn off() -> PasswordError {
        PasswordError::Unavailable("USB security keys are not built into this Aries".into())
    }
    pub fn available() -> bool {
        false
    }
    pub fn make_credential(
        _: &str,
        _: &[u8],
        _: &[u8],
        _: &str,
        _: &str,
        _: Option<&str>,
        _: bool,
        _: &[Vec<u8>],
    ) -> Result<KeyCreated, PasswordError> {
        Err(off())
    }
    pub fn get_assertion(
        _: &str,
        _: &[u8],
        _: &[Vec<u8>],
        _: Option<&str>,
    ) -> Result<Asserted, PasswordError> {
        Err(off())
    }
}

#[cfg(feature = "usb-keys")]
mod imp {
    use ctap_hid_fido2::fidokey::{GetAssertionArgsBuilder, MakeCredentialArgsBuilder};
    use ctap_hid_fido2::public_key_credential_user_entity::PublicKeyCredentialUserEntity;
    use ctap_hid_fido2::{Cfg, FidoKeyHidFactory};

    use super::*;

    fn device_error(error: impl std::fmt::Display) -> PasswordError {
        PasswordError::Unavailable(format!("security key: {error}"))
    }

    pub fn available() -> bool {
        !ctap_hid_fido2::get_fidokey_devices().is_empty()
    }

    pub fn make_credential(
        rp_id: &str,
        client_data_json: &[u8],
        user_handle: &[u8],
        user_name: &str,
        display_name: &str,
        pin: Option<&str>,
        resident: bool,
        exclude: &[Vec<u8>],
    ) -> Result<KeyCreated, PasswordError> {
        let user = PublicKeyCredentialUserEntity::new(Some(user_handle), Some(user_name), Some(display_name));
        let mut builder = MakeCredentialArgsBuilder::new(rp_id, client_data_json).user_entity(&user);
        builder = match pin {
            Some(pin) => builder.pin(pin),
            None => builder.without_pin_and_uv(),
        };
        if resident {
            builder = builder.resident_key();
        }
        for id in exclude {
            builder = builder.exclude_authenticator(id);
        }
        let args = builder.build();
        let device = FidoKeyHidFactory::create(&Cfg::init()).map_err(device_error)?;
        let attestation = device.make_credential_with_args(&args).map_err(device_error)?;

        let object = crate::passkey::none_attestation(&attestation.auth_data);
        Ok(KeyCreated {
            credential_id: attestation.credential_descriptor.id.clone(),
            auth_data: attestation.auth_data.clone(),
            attestation_object: object,
            public_key_spki: crate::passkey::spki_from_auth_data(&attestation.auth_data),
        })
    }

    pub fn get_assertion(
        rp_id: &str,
        client_data_json: &[u8],
        allow: &[Vec<u8>],
        pin: Option<&str>,
    ) -> Result<Asserted, PasswordError> {
        let mut builder = GetAssertionArgsBuilder::new(rp_id, client_data_json);
        builder = match pin {
            Some(pin) => builder.pin(pin),
            None => builder.without_pin_and_uv(),
        };
        for id in allow {
            builder = builder.add_credential_id(id);
        }
        let args = builder.build();
        let device = FidoKeyHidFactory::create(&Cfg::init()).map_err(device_error)?;
        let assertions = device.get_assertion_with_args(&args).map_err(device_error)?;
        let first = assertions.into_iter().next().ok_or(PasswordError::NotFound)?;
        Ok(Asserted {
            credential_id: first.credential_id,
            auth_data: first.auth_data,
            signature: first.signature,
            user_handle: first.user.id,
        })
    }
}

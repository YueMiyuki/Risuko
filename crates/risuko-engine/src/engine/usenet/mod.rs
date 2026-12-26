mod assembly;
mod budget;
mod capacity;
mod claim;
pub(crate) mod cleanup;
mod client;
mod credentials;
mod download;
mod error;
mod fetch;
pub(crate) mod limits;
mod nntp;
mod nzb;
pub(crate) mod par2;
mod profile;
mod providers;
mod repair;
mod server;
mod sidecar;
mod volumes;
mod xml;
mod yenc;

#[cfg(test)]
mod testing;

pub use capacity::{ProviderConnectionCapacityRegistry, ProviderConnectionLease};
pub(crate) use credentials::{
    ensure_file_usenet_credential_resolver, set_file_usenet_credential_resolver,
};
pub use credentials::{
    set_usenet_credential_resolver, usenet_credential_fallback_path, usenet_credential_resolver,
    FileUsenetCredentialResolver, ResolveFuture, UsenetCredentialResolver, UsenetCredentials,
};
pub(crate) use download::{run_usenet_download, UsenetEvent};
pub use error::NntpError;
pub use nntp::NntpConnection;
pub use nzb::{parse, Nzb};
pub use profile::{profiles_from_options, validate_provider_profile, UsenetProviderProfile};
pub use sidecar::{partial_path, resume_sidecar_path};
pub use volumes::deferred_par2_volumes;

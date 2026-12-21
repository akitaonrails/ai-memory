//! OAuth 2.1 sign-in for the `/mcp` endpoint (opt-in, issue #2950).

mod authorize;
mod clients;
mod config;
mod metadata;
mod token;

use std::sync::Arc;

use ai_memory_store::{ReaderPool, TokenPepper, WriterHandle};

use crate::auth::OAuthBearer;
use crate::human_auth::{Cidr, HumanAuthRuntime, LoginLimiter};

pub use clients::*;

pub use authorize::engine_router;
pub use config::*;
pub use metadata::well_known_router;
pub use token::token_router;

/// Which sign-in methods the authorization page offers.
#[derive(Clone, Copy)]
pub struct SignInMethods {
    /// Username and password.
    pub password: bool,
    /// A native `aim_` key.
    pub api_key: bool,
}

/// Shared state of the OAuth engine routes.
#[derive(Clone)]
pub struct OAuthState {
    inner: Arc<Inner>,
}

struct Inner {
    settings: OAuthSettings,
    reader: ReaderPool,
    writer: WriterHandle,
    pepper: Option<TokenPepper>,
    sign_in: SignInMethods,
    clients: ClientRegistry,
    limiter: Arc<LoginLimiter>,
    trusted_proxy_cidrs: Vec<Cidr>,
}

impl OAuthState {
    /// Builds the engine state.
    ///
    /// The password sign-in shares the login limiter and the trusted-proxy
    /// CIDRs of `human` so a guesser cannot get a second budget by switching
    /// from `/auth/login` to the authorization page. Without human auth there
    /// is nothing to share: the limiter is a fresh default one, which only the
    /// key sign-in uses, and no proxy is trusted.
    #[must_use]
    pub fn new(
        settings: OAuthSettings,
        reader: ReaderPool,
        writer: WriterHandle,
        pepper: Option<TokenPepper>,
        human: Option<HumanAuthRuntime>,
        sign_in: SignInMethods,
    ) -> Self {
        let (limiter, trusted_proxy_cidrs) = match human {
            Some(h) => (h.limiter, h.trusted_proxy_cidrs),
            None => (Arc::new(LoginLimiter::default()), Vec::new()),
        };
        let clients = ClientRegistry::new(settings.client_origins.clone());
        Self {
            inner: Arc::new(Inner {
                settings,
                reader,
                writer,
                pepper,
                sign_in,
                clients,
                limiter,
                trusted_proxy_cidrs,
            }),
        }
    }

    /// Replaces the client registry, so tests can shorten its timeouts.
    #[must_use]
    pub fn with_clients(self, clients: ClientRegistry) -> Self {
        let i = &*self.inner;
        Self {
            inner: Arc::new(Inner {
                settings: i.settings.clone(),
                reader: i.reader.clone(),
                writer: i.writer.clone(),
                pepper: i.pepper.clone(),
                sign_in: i.sign_in,
                clients,
                limiter: i.limiter.clone(),
                trusted_proxy_cidrs: i.trusted_proxy_cidrs.clone(),
            }),
        }
    }

    /// The `/mcp` bearer rung for [`crate::auth::AuthState::with_oauth`].
    #[must_use]
    pub fn bearer(&self) -> OAuthBearer {
        let i = &self.inner;
        OAuthBearer {
            resource: i.settings.issuer.resource(),
            resource_metadata_url: i.settings.issuer.resource_metadata_url(),
            reader: i.reader.clone(),
            writer: i.writer.clone(),
        }
    }

    pub(crate) fn issuer(&self) -> &Issuer {
        &self.inner.settings.issuer
    }

    pub(crate) fn writer(&self) -> &WriterHandle {
        &self.inner.writer
    }

    pub(crate) fn limiter(&self) -> &Arc<LoginLimiter> {
        &self.inner.limiter
    }

    pub(crate) fn trusted_proxy_cidrs(&self) -> &[Cidr] {
        &self.inner.trusted_proxy_cidrs
    }

    pub(crate) fn reader(&self) -> &ReaderPool {
        &self.inner.reader
    }

    pub(crate) fn pepper(&self) -> Option<&TokenPepper> {
        self.inner.pepper.as_ref()
    }

    pub(crate) fn sign_in(&self) -> SignInMethods {
        self.inner.sign_in
    }

    pub(crate) fn clients(&self) -> &ClientRegistry {
        &self.inner.clients
    }
}

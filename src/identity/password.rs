use std::sync::Arc;

use argon2::{
    Algorithm, Argon2, Params, PasswordHasher as _, PasswordVerifier as _, Version,
    password_hash::Error as PhcError,
};
use rand::{TryRng, rngs::SysRng};
use thiserror::Error;
use tokio::{sync::Semaphore, task::JoinError};

use super::{
    Identity, IdentityError,
    input::Password,
    pin::{self, Pin, PinIterations, VerifierError},
};

// OWASP's Argon2id row of 19 MiB with 2 iterations and 1 lane. A working default until the
// benchmark on the VM of team item 9.
const MEMORY_KIB: u32 = 19 * 1024;
const ITERATIONS: u32 = 2;
const LANES: u32 = 1;
const SALT_LEN: usize = 16;

// Each hash holds MEMORY_KIB and a core for its whole run, so two at a time can hold both vCPUs of
// the VM. A starting value until the benchmark of team item 9.
const CONCURRENT_HASHES: usize = 2;

#[derive(Debug, Error)]
pub enum HashError {
    #[error("the hashes in flight are at the cap")]
    Busy,
    #[error("the operating system gave no random bytes: {0}")]
    Random(#[from] rand::rngs::SysError),
    #[error("the Argon2 parameters or the hash were refused: {0}")]
    Argon2(String),
    #[error("the hashing task did not finish: {0}")]
    Task(#[from] JoinError),
    #[error(transparent)]
    Verifier(#[from] VerifierError),
}

/// What a password check found, for the identity function that then counts it or acts on it.
pub(super) struct CheckedPassword {
    /// The hash the password was checked against, or none for an email without an account. The
    /// function compares it with the stored one under its row lock.
    pub(super) stored_hash: Option<String>,
    pub(super) password_ok: bool,
}

impl Identity {
    /// The one password check of sign-in and of a password change. Every email costs one Argon2
    /// check, whether it has an account or not.
    pub(super) async fn check_password(
        &self,
        email: &str,
        password: Password,
    ) -> Result<CheckedPassword, IdentityError> {
        let stored_hash: Option<String> = self
            .call("select identity_find_account($1)", [email.into()])
            .await?;
        let password_ok = self.hasher.verify(password, stored_hash.clone()).await?;
        Ok(CheckedPassword {
            stored_hash,
            password_ok,
        })
    }

    /// Whether the password matches a hash that is not of an account, as the one of a member of the
    /// Lumio staff is. With no hash it costs the same work and answers false.
    pub async fn verify_password(
        &self,
        password: Password,
        stored_hash: Option<String>,
    ) -> Result<bool, IdentityError> {
        Ok(self.hasher.verify(password, stored_hash).await?)
    }

    /// The hash of a password that is not of an account.
    pub async fn hash_password(&self, password: Password) -> Result<String, IdentityError> {
        Ok(self.hasher.hash(password).await?)
    }

    /// The verifier of a PIN that a manager sets, with a new salt and the configured count.
    pub async fn pin_verifier(&self, pin: Pin) -> Result<String, IdentityError> {
        Ok(self.hasher.pin_verifier(pin, self.pin_iterations).await?)
    }

    /// Whether a typed PIN matches the verifier of a profile. A profile with no verifier costs the
    /// same work and answers false, so the time and the answer do not say which profiles have a PIN.
    pub async fn check_pin(&self, pin: Pin, stored: Option<String>) -> Result<bool, IdentityError> {
        Ok(self
            .hasher
            .check_pin(pin, stored, self.pin_iterations)
            .await?)
    }
}

/// Hashes and verifies passwords with Argon2id, and makes and checks PIN verifiers with PBKDF2, on
/// blocking threads, a few at a time.
#[derive(Clone)]
pub struct PasswordHasher {
    permits: Arc<Semaphore>,
    // Verified in place of a hash that does not exist, so an unknown email costs the same Argon2
    // work as a wrong password. Made with the parameters above, so they cannot drift apart.
    dummy_hash: Arc<str>,
}

impl PasswordHasher {
    pub fn new() -> Self {
        // Only startup runs this, with parameters that are constants.
        let dummy_hash = argon2id_hash(b"no account has this password", &[0; SALT_LEN])
            .expect("the fixed Argon2 parameters are valid");
        Self {
            permits: Arc::new(Semaphore::new(CONCURRENT_HASHES)),
            dummy_hash: dummy_hash.into(),
        }
    }

    // Runs the work on the blocking pool under one permit. It fails with `Busy` at once when the cap
    // is reached, rather than queueing: the semaphore is fair, so while one request waited for a
    // permit no other could get one. The permit moves into the task, so it is freed when the work is
    // done, even if the request that asked for it has gone.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, HashError> + Send + 'static,
    ) -> Result<T, HashError> {
        let permit = Arc::clone(&self.permits)
            .try_acquire_owned()
            .map_err(|_| HashError::Busy)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await?
    }

    /// The PHC string of the password. Fails with `Busy` at once when the cap is reached, rather
    /// than queueing, so a burst cannot pile up memory or requests.
    pub async fn hash(&self, password: Password) -> Result<String, HashError> {
        self.blocking(move || {
            let mut salt = [0; SALT_LEN];
            SysRng.try_fill_bytes(&mut salt)?;
            argon2id_hash(password.as_bytes(), &salt)
        })
        .await
    }

    /// The verifier of the PIN. It shares the permits of the password hashes, so the two together
    /// stay inside the blocking pool and the CPU of the VM. Fails with `Busy` like `hash`.
    pub(super) async fn pin_verifier(
        &self,
        pin: Pin,
        iterations: PinIterations,
    ) -> Result<String, HashError> {
        self.blocking(move || {
            let mut salt = [0; pin::SALT_LEN];
            SysRng.try_fill_bytes(&mut salt)?;
            Ok(pin::verifier(&pin, &salt, iterations))
        })
        .await
    }

    /// Whether the PIN matches the stored verifier, at the count the verifier names. With none it
    /// runs the same work at `iterations` and answers false. It shares the permits of the password
    /// hashes and fails with `Busy` like `hash`.
    pub(super) async fn check_pin(
        &self,
        pin: Pin,
        stored: Option<String>,
        iterations: PinIterations,
    ) -> Result<bool, HashError> {
        self.blocking(move || {
            Ok(match stored {
                Some(stored) => pin::matches(&pin, &stored)?,
                None => pin::dummy(&pin, iterations),
            })
        })
        .await
    }

    /// Whether the password matches the stored hash. With no stored hash it verifies against the
    /// dummy hash and answers false, so the work and the answer do not depend on the email.
    /// Fails with `Busy` like `hash`.
    pub async fn verify(
        &self,
        password: Password,
        stored_hash: Option<String>,
    ) -> Result<bool, HashError> {
        let dummy_hash = Arc::clone(&self.dummy_hash);
        self.blocking(move || {
            let hash = stored_hash.as_deref().unwrap_or(&dummy_hash);
            let matches = match Argon2::default().verify_password(password.as_bytes(), hash) {
                Ok(()) => true,
                Err(PhcError::PasswordInvalid) => false,
                Err(error) => return Err(argon2_failure(error)),
            };
            Ok(matches && stored_hash.is_some())
        })
        .await
    }
}

fn argon2id_hash(password: &[u8], salt: &[u8; SALT_LEN]) -> Result<String, HashError> {
    let params = Params::new(MEMORY_KIB, ITERATIONS, LANES, None).map_err(argon2_failure)?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(password, salt)
        .map(|hash| hash.to_string())
        .map_err(argon2_failure)
}

fn argon2_failure(error: impl std::fmt::Display) -> HashError {
    HashError::Argon2(error.to_string())
}

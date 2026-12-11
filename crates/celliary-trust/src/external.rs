use crate::root::{RootConfig, RootSigner};
use crate::{Result, TrustError};
use celliary_core::crypto::{CryptoError, decode, encode, verify_b64};
use celliary_core::model::AdapterKind;
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::thread;

pub trait CommandRunner {
    fn run(&self, argv: &[String], stdin: &[u8]) -> io::Result<Vec<u8>>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, argv: &[String], stdin: &[u8]) -> io::Result<Vec<u8>> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty command"))?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("stdin is not piped"))?;
        let (output, written) = thread::scope(|scope| {
            let writer = scope.spawn(move || input.write_all(stdin));
            let output = child.wait_with_output();
            let written = writer
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("stdin writer panicked")));
            (output, written)
        });
        let output = output?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "{program} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        written?;
        Ok(output.stdout)
    }
}

#[derive(Clone, Debug)]
pub struct ExternalSigner<R = SystemRunner> {
    command: Vec<String>,
    public_key: String,
    runner: R,
}

impl<R: CommandRunner> ExternalSigner<R> {
    pub fn new(command: Vec<String>, public_key: impl Into<String>, runner: R) -> Result<Self> {
        if command
            .first()
            .is_none_or(|program| program.trim().is_empty())
        {
            return Err(TrustError::format("signer command", "the command is empty"));
        }
        let public_key = public_key.into();
        if decode(&public_key)?.len() != 32 {
            return Err(CryptoError::KeyLength.into());
        }
        Ok(Self {
            command,
            public_key,
            runner,
        })
    }

    pub fn from_config(config: &RootConfig, runner: R) -> Result<Self> {
        match config {
            RootConfig::HardwareKey {
                public_key,
                command,
            } => Self::new(command.clone(), public_key, runner),
            _ => Err(TrustError::format("root config", "not a hardware key")),
        }
    }

    pub fn command(&self) -> &[String] {
        &self.command
    }

    pub fn config(&self) -> RootConfig {
        RootConfig::HardwareKey {
            public_key: self.public_key.clone(),
            command: self.command.clone(),
        }
    }
}

impl<R: CommandRunner> RootSigner for ExternalSigner<R> {
    fn kind(&self) -> AdapterKind {
        AdapterKind::HardwareKey
    }

    fn public_b64(&self) -> String {
        self.public_key.clone()
    }

    fn sign(&self, message: &[u8]) -> Result<String> {
        let mut input = encode(message);
        input.push('\n');
        let output = self
            .runner
            .run(&self.command, input.as_bytes())
            .map_err(|e| TrustError::Signer(e.to_string()))?;
        let signature = String::from_utf8(output)
            .map_err(|_| {
                TrustError::Signer("the signer printed something that is not text".into())
            })?
            .trim()
            .to_owned();
        verify_b64(&self.public_key, message, &signature).map_err(|_| TrustError::BadSignature)?;
        Ok(signature)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use celliary_core::action::{Action, root_message};
    use celliary_core::crypto::KeyPair;
    use std::cell::RefCell;

    pub(crate) struct FakeRunner {
        pub key: KeyPair,
        pub calls: RefCell<Vec<Vec<String>>>,
    }

    impl FakeRunner {
        pub fn new(key: KeyPair) -> Self {
            Self {
                key,
                calls: RefCell::default(),
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, argv: &[String], stdin: &[u8]) -> io::Result<Vec<u8>> {
            self.calls.borrow_mut().push(argv.to_vec());
            let text = std::str::from_utf8(stdin).map_err(io::Error::other)?;
            let message = decode(text).map_err(|e| io::Error::other(e.to_string()))?;
            Ok(format!("{}\n", self.key.sign_b64(&message)).into_bytes())
        }
    }

    pub(crate) struct FailingRunner;

    impl CommandRunner for FailingRunner {
        fn run(&self, _: &[String], _: &[u8]) -> io::Result<Vec<u8>> {
            Err(io::Error::other("device not present"))
        }
    }

    struct GarbageRunner;

    impl CommandRunner for GarbageRunner {
        fn run(&self, _: &[String], _: &[u8]) -> io::Result<Vec<u8>> {
            Ok(b"not a signature\n".to_vec())
        }
    }

    fn command() -> Vec<String> {
        vec!["celliary-hw-sign".into(), "--slot".into(), "9c".into()]
    }

    #[test]
    fn signs_through_runner() {
        let key = KeyPair::generate();
        let signer =
            ExternalSigner::new(command(), key.public_b64(), FakeRunner::new(key.clone())).unwrap();
        let action = Action::Note {
            text: "root".into(),
        };
        let sig = signer.sign_action(&action).unwrap();
        verify_b64(&key.public_b64(), &root_message(&action), &sig).unwrap();
        assert_eq!(signer.runner.calls.borrow().as_slice(), [command()]);
        assert_eq!(signer.kind(), AdapterKind::HardwareKey);
        let config = signer.config();
        let again = ExternalSigner::from_config(&config, FakeRunner::new(key)).unwrap();
        assert_eq!(again.command(), command().as_slice());
    }

    #[test]
    fn rejects_bad_signatures_and_failures() {
        let key = KeyPair::generate();
        let impostor = ExternalSigner::new(
            command(),
            key.public_b64(),
            FakeRunner::new(KeyPair::generate()),
        )
        .unwrap();
        assert_eq!(
            impostor.sign(b"message").unwrap_err(),
            TrustError::BadSignature
        );
        let garbage = ExternalSigner::new(command(), key.public_b64(), GarbageRunner).unwrap();
        assert_eq!(
            garbage.sign(b"message").unwrap_err(),
            TrustError::BadSignature
        );
        let failing = ExternalSigner::new(command(), key.public_b64(), FailingRunner).unwrap();
        assert_eq!(
            failing.sign(b"message").unwrap_err(),
            TrustError::Signer("device not present".into())
        );
        assert!(ExternalSigner::new(vec![], key.public_b64(), FailingRunner).is_err());
        assert!(ExternalSigner::new(command(), "c2hvcnQ", FailingRunner).is_err());
    }
}

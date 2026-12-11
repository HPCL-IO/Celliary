use crate::root::RootSigner;
use crate::{Result, TrustError};
use celliary_core::action::{Action, root_message};
use celliary_core::crypto::{CryptoError, decode, fingerprint, verify_b64};
use celliary_core::model::RootThreshold;
use std::collections::BTreeSet;

pub fn validate_threshold(threshold: &RootThreshold) -> Result<()> {
    let n = threshold.keys.len();
    if threshold.k == 0 || usize::from(threshold.k) > n {
        return Err(TrustError::InvalidThreshold {
            k: threshold.k.into(),
            n,
        });
    }
    if threshold.keys.iter().collect::<BTreeSet<_>>().len() != n {
        return Err(TrustError::format(
            "root threshold",
            "a key appears more than once",
        ));
    }
    for key in &threshold.keys {
        if decode(key)?.len() != 32 {
            return Err(CryptoError::KeyLength.into());
        }
    }
    Ok(())
}

pub fn collect_root_sigs(
    action: &Action,
    threshold: &RootThreshold,
    signers: &[&dyn RootSigner],
) -> Result<Vec<String>> {
    validate_threshold(threshold)?;
    let publics: Vec<String> = signers.iter().map(|s| s.public_b64()).collect();
    if let Some(unknown) = publics.iter().find(|p| !threshold.keys.contains(p)) {
        return Err(TrustError::UnknownKey(fingerprint(unknown)));
    }
    let need = usize::from(threshold.k);
    let message = root_message(action);
    let mut signed = BTreeSet::new();
    let mut sigs = Vec::with_capacity(need);
    let mut failures = Vec::new();
    for (signer, public) in signers.iter().zip(&publics) {
        if signed.len() >= need {
            break;
        }
        if signed.contains(public) {
            continue;
        }
        let result = signer.sign(&message).and_then(|sig| {
            verify_b64(public, &message, &sig).map_err(|_| TrustError::BadSignature)?;
            Ok(sig)
        });
        match result {
            Ok(sig) => {
                signed.insert(public);
                sigs.push(sig);
            }
            Err(error) => failures.push(format!("{}: {error}", fingerprint(public))),
        }
    }
    if signed.len() < need {
        return Err(TrustError::Threshold {
            have: signed.len(),
            need,
            failures,
        });
    }
    Ok(sigs)
}

pub fn count_root_sigs(action: &Action, threshold: &RootThreshold, sigs: &[String]) -> usize {
    let message = root_message(action);
    threshold
        .keys
        .iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|key| {
            sigs.iter()
                .any(|sig| verify_b64(key, &message, sig).is_ok())
        })
        .count()
}

pub fn check_root_sigs(action: &Action, threshold: &RootThreshold, sigs: &[String]) -> Result<()> {
    let have = count_root_sigs(action, threshold, sigs);
    let need = usize::from(threshold.k);
    if have >= need {
        Ok(())
    } else {
        Err(TrustError::Threshold {
            have,
            need,
            failures: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external::ExternalSigner;
    use crate::external::tests::{FailingRunner, FakeRunner};
    use crate::root::LocalSigner;
    use celliary_core::crypto::KeyPair;
    use celliary_core::model::AdapterKind;

    struct Admins {
        keys: Vec<KeyPair>,
        threshold: RootThreshold,
    }

    fn admins() -> Admins {
        let keys: Vec<KeyPair> = (0..3).map(|_| KeyPair::generate()).collect();
        let threshold = RootThreshold {
            k: 2,
            keys: keys.iter().map(KeyPair::public_b64).collect(),
        };
        Admins { keys, threshold }
    }

    fn local(key: &KeyPair) -> LocalSigner {
        LocalSigner::new(AdapterKind::KeyFile, key.clone())
    }

    #[test]
    fn collects_k_of_n() {
        let Admins { keys, threshold } = admins();
        let action = Action::RootThresholdSet {
            threshold: Some(threshold.clone()),
        };
        let a = local(&keys[0]);
        let b = ExternalSigner::new(
            vec!["hw".into()],
            keys[1].public_b64(),
            FakeRunner::new(keys[1].clone()),
        )
        .unwrap();
        let c = local(&keys[2]);
        let sigs = collect_root_sigs(&action, &threshold, &[&a, &b, &c]).unwrap();
        assert_eq!(sigs.len(), 2);
        check_root_sigs(&action, &threshold, &sigs).unwrap();
        assert_eq!(count_root_sigs(&action, &threshold, &sigs), 2);
        let other = Action::Note {
            text: "different".into(),
        };
        assert_eq!(count_root_sigs(&other, &threshold, &sigs), 0);
    }

    #[test]
    fn duplicates_failures_and_strangers() {
        let Admins { keys, threshold } = admins();
        let action = Action::Note { text: "x".into() };
        let a = local(&keys[0]);
        let again = local(&keys[0]);
        let err = collect_root_sigs(&action, &threshold, &[&a, &again]).unwrap_err();
        assert!(matches!(
            err,
            TrustError::Threshold {
                have: 1,
                need: 2,
                ..
            }
        ));

        let broken =
            ExternalSigner::new(vec!["hw".into()], keys[1].public_b64(), FailingRunner).unwrap();
        let err = collect_root_sigs(&action, &threshold, &[&a, &broken]).unwrap_err();
        assert!(err.to_string().contains("device not present"), "{err}");
        let c = local(&keys[2]);
        assert_eq!(
            collect_root_sigs(&action, &threshold, &[&broken, &a, &c])
                .unwrap()
                .len(),
            2
        );

        let stranger = local(&KeyPair::generate());
        assert!(matches!(
            collect_root_sigs(&action, &threshold, &[&a, &stranger]),
            Err(TrustError::UnknownKey(_))
        ));

        let sig = a.sign(&root_message(&action)).unwrap();
        assert!(matches!(
            check_root_sigs(&action, &threshold, &[sig.clone(), sig]),
            Err(TrustError::Threshold {
                have: 1,
                need: 2,
                ..
            })
        ));
    }

    #[test]
    fn validates_thresholds() {
        let Admins { threshold, .. } = admins();
        validate_threshold(&threshold).unwrap();
        let mut zero = threshold.clone();
        zero.k = 0;
        assert!(validate_threshold(&zero).is_err());
        let mut too_many = threshold.clone();
        too_many.k = 4;
        assert!(validate_threshold(&too_many).is_err());
        let mut duplicate = threshold;
        duplicate.keys[1] = duplicate.keys[0].clone();
        assert!(validate_threshold(&duplicate).is_err());
    }
}

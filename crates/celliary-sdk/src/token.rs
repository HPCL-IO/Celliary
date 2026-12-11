use crate::ids::AppRef;
use celliary_core::crypto::{KeyPair, verify_b64};
use celliary_core::{AppId, CombState, LevelId, ServerId, ServerState};

pub const PREFIX: &str = "cat1";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("malformed application token")]
    Malformed,
    #[error("the token was issued by an unknown server")]
    UnknownIssuer,
    #[error("the issuing server was removed from the comb")]
    IssuerRemoved,
    #[error("bad token signature")]
    Signature,
    #[error("application {0} is not deployed")]
    NoApp(String),
}

fn message(app: &AppRef, server: &ServerId) -> Vec<u8> {
    format!(
        "celliary-app-token-v1\n{}\n{}\n{server}",
        app.level, app.app
    )
    .into_bytes()
}

pub fn issue(key: &KeyPair, server: &ServerId, app: &AppRef) -> String {
    let sig = key.sign_b64(&message(app, server));
    format!("{PREFIX}.{}.{}.{server}.{sig}", app.level, app.app)
}

pub fn parse(token: &str) -> Result<(AppRef, ServerId, &str), TokenError> {
    let mut it = token.trim().splitn(5, '.');
    let (Some(prefix), Some(level), Some(app), Some(server), Some(sig)) =
        (it.next(), it.next(), it.next(), it.next(), it.next())
    else {
        return Err(TokenError::Malformed);
    };
    if prefix != PREFIX || sig.contains('.') {
        return Err(TokenError::Malformed);
    }
    let app = AppRef::new(
        LevelId::new(level).map_err(|_| TokenError::Malformed)?,
        AppId::new(app).map_err(|_| TokenError::Malformed)?,
    );
    let server = ServerId::new(server).map_err(|_| TokenError::Malformed)?;
    Ok((app, server, sig))
}

pub fn verify(state: &CombState, token: &str) -> Result<(AppRef, ServerId), TokenError> {
    let (app, server, sig) = parse(token)?;
    let issuer = state
        .servers
        .get(&server)
        .ok_or(TokenError::UnknownIssuer)?;
    if issuer.state == ServerState::Removed {
        return Err(TokenError::IssuerRemoved);
    }
    verify_b64(&issuer.public_key, &message(&app, &server), sig)
        .map_err(|_| TokenError::Signature)?;
    if !state
        .apps
        .get(&app.level)
        .is_some_and(|apps| apps.contains_key(&app.app))
    {
        return Err(TokenError::NoApp(app.to_string()));
    }
    Ok((app, server))
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;
    use celliary_core::{Action, Author};

    #[test]
    fn tokens_are_stable_and_checked_against_the_journal() {
        let mut f = Fixture::new("acme");
        let ids = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        f.write(
            &ids[0],
            Author::Admin(celliary_core::AdminId::new("owner").unwrap()),
            Action::LevelCreate {
                level: LevelId::new("prod").unwrap(),
                name: "prod".into(),
                kind: celliary_core::LevelKind::Production,
                priority: 1,
                servers: None,
                domain_prefix: None,
                resource_share: 100,
            },
        );
        f.write(
            &ids[0],
            Author::Admin(celliary_core::AdminId::new("owner").unwrap()),
            Action::AppDeploy {
                level: LevelId::new("prod").unwrap(),
                app: AppId::new("chat").unwrap(),
                manifest: String::new(),
                version: "1".into(),
            },
        );
        let state = f.state();
        let app = AppRef::parse("prod", "chat").unwrap();
        let key = f.keys[&ids[0]].clone();
        let t = issue(&key, &ids[0], &app);
        assert_eq!(t, issue(&key, &ids[0], &app));
        assert_eq!(verify(&state, &t), Ok((app.clone(), ids[0].clone())));
        let other = issue(&f.keys[&ids[1]], &ids[0], &app);
        assert_eq!(verify(&state, &other), Err(TokenError::Signature));
        let ghost = AppRef::parse("prod", "ghost").unwrap();
        let t2 = issue(&key, &ids[0], &ghost);
        assert!(matches!(verify(&state, &t2), Err(TokenError::NoApp(_))));
        assert_eq!(verify(&state, "nonsense"), Err(TokenError::Malformed));
        let forged = t.replace("prod.chat", "prod.chats");
        assert!(verify(&state, &forged).is_err());
    }
}

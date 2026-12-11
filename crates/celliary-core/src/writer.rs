use crate::action::{Action, Draft, root_message};
use crate::crypto::KeyPair;
use crate::entry::{Author, Entry, EntryId, Unsigned, VersionVector, genesis_id};
use crate::hlc::Hlc;
use crate::id::*;

pub struct EntryWriter {
    origin: Option<ServerId>,
    cell: Option<CellId>,
    key: KeyPair,
    next_seq: u64,
}

impl EntryWriter {
    pub fn genesis(root: KeyPair) -> Self {
        Self {
            origin: None,
            cell: None,
            key: root,
            next_seq: 1,
        }
    }

    pub fn node(server: ServerId, cell: CellId, key: KeyPair, next_seq: u64) -> Self {
        Self {
            origin: Some(server),
            cell: Some(cell),
            key,
            next_seq: next_seq.max(1),
        }
    }

    pub fn origin(&self) -> Option<&ServerId> {
        self.origin.as_ref()
    }

    pub fn cell(&self) -> Option<&CellId> {
        self.cell.as_ref()
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn public_b64(&self) -> String {
        self.key.public_b64()
    }

    pub fn write(&mut self, hlc: Hlc, author: Author, seen: VersionVector, draft: Draft) -> Entry {
        let e = self.sign_next(hlc, author, seen, draft);
        self.advance();
        e
    }

    pub fn advance(&mut self) {
        self.next_seq += 1;
    }

    pub fn sign_next(&self, hlc: Hlc, author: Author, seen: VersionVector, draft: Draft) -> Entry {
        let id = match &self.origin {
            Some(server) => EntryId {
                origin: server.clone(),
                seq: self.next_seq,
            },
            None => genesis_id(self.next_seq),
        };
        Unsigned {
            id,
            hlc: draft.at.unwrap_or(hlc),
            cell: self.cell.clone(),
            author,
            seen,
            action: draft.action,
            split_confirmed: draft.split_confirmed,
            root_sigs: draft.root_sigs,
        }
        .sign(&self.key)
    }
}

pub fn root_sign(root: &KeyPair, action: &Action) -> String {
    root.sign_b64(&root_message(action))
}

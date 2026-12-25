use bc_host::{api::*, dispatch, Git, Memory, MemoryRemote};
use tempfile::TempDir;
fn lunch() -> Event {
    let wire: Envelope<Request> =
        serde_json::from_str(include_str!("../../../fixtures/save.json")).unwrap();
    assert_eq!(wire.version, VERSION);
    let Request::Save(e) = wire.body else {
        panic!()
    };
    e
}

fn ledger(s: &mut dyn Storage) -> Ledger {
    let Reply::Ledger(l) = dispatch(s, Request::GetLedger).unwrap() else {
        panic!()
    };
    l
}

fn history(s: &mut dyn Storage) -> Vec<HistoryEntry> {
    let Reply::History(h) = dispatch(s, Request::ReadHistory).unwrap() else {
        panic!()
    };
    h
}

fn save(s: &mut dyn Storage, e: &Event) {
    assert_eq!(
        dispatch(s, Request::Save(e.clone())),
        Ok(Reply::Saved(e.id))
    )
}

fn sync(s: &mut dyn Storage) {
    assert_eq!(dispatch(s, Request::Sync), Ok(Reply::Synced))
}

fn edit(prev: &Event, amount: &str, by: Id) -> Event {
    let mut e = prev.clone();
    e.id = Id::new_v4();
    e.kind = Kind::Update;
    e.by = by;
    e.previous = vec![prev.id];
    e.value.as_mut().unwrap().amount = amount.into();
    e
}

fn balances(s: &mut dyn Storage) -> Vec<String> {
    ledger(s)
        .balances
        .unwrap()
        .into_iter()
        .map(|b| b.payable)
        .collect()
}

fn compare(a: &mut dyn Storage, b: &mut dyn Storage) {
    assert_eq!(a.load(), b.load());
    assert_eq!(ledger(a), ledger(b));
    assert_eq!(history(a), history(b));
}

fn move_to(s: &mut dyn Storage, mut dest: impl Storage) {
    dest.import(&s.load().unwrap()).unwrap();
    compare(s, &mut dest);
}

fn exercise(git: bool, reverse: bool) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let shared = MemoryRemote::default();
    let open = |name: &str| -> Box<dyn Storage> {
        if git {
            Box::new(Git::open(&root.join(name), &root.join("remote.git")).unwrap())
        } else {
            Box::new(Memory::new(shared.clone()))
        }
    };
    let mut first = open("a");
    let mut second = open("b");
    let create = lunch();
    save(&mut *first, &create);
    save(&mut *first, &create);
    let expected: Envelope<Reply> =
        serde_json::from_str(include_str!("../../../fixtures/ledger.json")).unwrap();
    assert_eq!(Reply::Ledger(ledger(&mut *first)), expected.body);
    assert_eq!(history(&mut *first).len(), 1);
    move_to(&mut *first, Memory::new(MemoryRemote::default()));
    if git {
        drop(first);
        first = open("a");
    }
    let a = &mut *first;
    let b = &mut *second;
    assert_eq!(ledger(a).pending, 1);
    sync(a);
    sync(a);
    sync(b);
    compare(a, b);
    assert_eq!(ledger(a).pending, 0);
    assert_eq!(history(b).len(), 1);
    let left = edit(&create, "15", ANA);
    let right = edit(&create, "18", BO);
    save(a, &left);
    save(b, &right);
    if reverse {
        sync(b);
        sync(a);
        sync(b)
    } else {
        sync(a);
        sync(b);
        sync(a)
    }
    compare(a, b);
    let l = ledger(a);
    assert_eq!(l.balances, None);
    assert!(l.expenses.is_empty());
    assert_eq!(l.disputes[&create.expense_id].len(), 2);
    move_to(
        a,
        Git::open(&root.join("archive"), &root.join("backup.git")).unwrap(),
    );
    assert_eq!(
        dispatch(a, Request::Save(edit(&left, "21", ANA))),
        Err(Error::Stale)
    );
    let mut decision = edit(&right, "18", ANA);
    decision.kind = Kind::Resolve;
    assert_eq!(
        dispatch(a, Request::Save(decision.clone())),
        Err(Error::Stale)
    );
    decision.previous.push(left.id);
    save(a, &decision);
    sync(a);
    sync(b);
    sync(b);
    compare(a, b);
    assert_eq!(balances(b), ["9.00", "-9.00", "0.00"]);
    assert_eq!(history(b).last().unwrap().before.len(), 2);
    let mut deleted = edit(&decision, "18", BO);
    deleted.kind = Kind::Delete;
    deleted.value = None;
    save(b, &deleted);
    sync(b);
    sync(a);
    compare(a, b);
    assert!(ledger(a).expenses.is_empty());
    assert_eq!(balances(a), ["0.00", "0.00", "0.00"]);
    let h = history(a);
    assert_eq!(h.len(), 5);
    assert_eq!(h[4].before, [right.value]);
    move_to(a, Memory::new(MemoryRemote::default()));
}

#[test]
fn two_devices() {
    for git in [false, true] {
        for reverse in [false, true] {
            exercise(git, reverse)
        }
    }
}

fn accounting(s: &mut dyn Storage) {
    let mut e = lunch();
    let v = e.value.as_mut().unwrap();
    v.amount = "100".into();
    v.splits[0].share = Share::Fixed("20".into());
    v.splits.push(Split {
        entity_id: CY,
        share: v.splits[1].share.clone(),
    });
    save(s, &e);
    assert_eq!(balances(s), ["80.00", "-40.00", "-40.00"]);
    let mut thirds = edit(&e, "100", ANA);
    for split in &mut thirds.value.as_mut().unwrap().splits {
        split.share = Share::Ratio(Fraction {
            numerator: "1".into(),
            denominator: "3".into(),
        });
    }
    save(s, &thirds);
    assert_eq!(balances(s), ["66.67", "-33.33", "-33.34"]);
    assert_eq!(
        ledger(s).balances.unwrap()[0].exact,
        Fraction {
            numerator: "200".into(),
            denominator: "3".into()
        }
    );
    let before = s.load().unwrap();
    let mut bad = edit(&thirds, "123", ANA);
    bad.value.as_mut().unwrap().splits.pop();
    assert_eq!(dispatch(s, Request::Save(bad)), Err(Error::Invalid));
    assert_eq!(
        dispatch(s, Request::Save(edit(&thirds, "-5", ANA))),
        Err(Error::Invalid)
    );
    let mut reused = e.clone();
    reused.value.as_mut().unwrap().amount = "120".into();
    assert_eq!(dispatch(s, Request::Save(reused)), Err(Error::DuplicateId));
    assert_eq!(s.commit(&edit(&e, "40", ANA)), Err(Error::Stale));
    assert_eq!(s.load().unwrap(), before);
}

#[test]
fn mixed_and_thirds() {
    accounting(&mut Memory::new(MemoryRemote::default()));
    let dir = TempDir::new().unwrap();
    accounting(&mut Git::open(&dir.path().join("a"), &dir.path().join("remote.git")).unwrap());
}

#[test]
fn failed_completion() {
    let snap = Snapshot::default();
    let r = bc_core::execute(&snap, Request::Save(lunch()), |_| Completion {
        result: Err(Error::Storage),
    });
    assert_eq!(r, Err(Error::Storage));
    assert!(snap.events.is_empty());
}

#[test]
fn new_branch_invalidates_review_and_concurrent_decisions_reopen() {
    let remote = MemoryRemote::default();
    let mut a = Memory::new(remote.clone());
    let mut b = Memory::new(remote.clone());
    let mut c = Memory::new(remote);
    let base = lunch();
    save(&mut a, &base);
    sync(&mut a);
    sync(&mut b);
    sync(&mut c);
    let left = edit(&base, "15", ANA);
    let right = edit(&base, "18", BO);
    let third = edit(&base, "19", CY);
    save(&mut a, &left);
    save(&mut b, &right);
    save(&mut c, &third);
    sync(&mut b);
    sync(&mut a);
    let mut review = edit(&right, "18", BO);
    review.kind = Kind::Resolve;
    review.previous.push(left.id);
    sync(&mut c);
    sync(&mut a);
    sync(&mut b);
    let before = a.load().unwrap();
    assert_eq!(
        dispatch(&mut a, Request::Save(review.clone())),
        Err(Error::Stale)
    );
    assert_eq!(a.load().unwrap(), before);
    review.previous.push(third.id);
    save(&mut a, &review);
    let mut delete = review.clone();
    delete.id = Id::new_v4();
    delete.value = None;
    save(&mut b, &delete);
    sync(&mut a);
    sync(&mut b);
    sync(&mut a);
    compare(&mut a, &mut b);
    let l = ledger(&mut a);
    assert!(l.balances.is_none());
    assert_eq!(l.disputes[&base.expense_id].len(), 2);
    let mut final_choice = delete.clone();
    final_choice.id = Id::new_v4();
    final_choice.previous = vec![review.id, delete.id];
    save(&mut a, &final_choice);
    assert_eq!(balances(&mut a), ["0.00", "0.00", "0.00"]);
}

#[test]
fn inaccessible_remote_keeps_local_history_and_pending() {
    let dir = TempDir::new().unwrap();
    let local = dir.path().join("a");
    let remote = dir.path().join("remote.git");
    let mut a = Git::open(&local, &remote).unwrap();
    let base = lunch();
    save(&mut a, &base);
    sync(&mut a);
    drop(a);
    let backup = dir.path().join("away");
    std::fs::rename(&remote, &backup).unwrap();
    std::fs::write(&remote, b"unavailable").unwrap();
    let mut reopened = Git::open(&local, &remote).unwrap();
    save(&mut reopened, &edit(&base, "15", ANA));
    let before = reopened.load().unwrap();
    assert!(reopened.sync().is_err());
    assert_eq!(reopened.load().unwrap(), before);
    assert_eq!(ledger(&mut reopened).pending, 1);
    assert_eq!(history(&mut reopened).len(), 2);
    std::fs::remove_file(&remote).unwrap();
    std::fs::rename(&backup, &remote).unwrap();
    sync(&mut reopened);
    assert_eq!(ledger(&mut reopened).pending, 0);
}

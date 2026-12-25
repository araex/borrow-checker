use bc_host::{api::*, Action, BalanceDirection, Client, Direction, Form, Screen};
use tempfile::tempdir;

fn send(client: &mut Client, action: Action) -> Screen {
    let s = client.send(action);
    assert_eq!(s.error, None);
    s
}

fn balance_view(s: &Screen) -> Vec<(String, String, BalanceDirection)> {
    s.balances
        .iter()
        .map(|b| (b.person.clone(), b.amount.clone(), b.direction))
        .collect()
}

fn balance(
    person: &str,
    amount: &str,
    direction: BalanceDirection,
) -> (String, String, BalanceDirection) {
    (person.into(), amount.into(), direction)
}

#[test]
fn native_and_json_share_one_trip() {
    let dir = tempdir().unwrap();
    let mut native = Client::open(dir.path().into());
    let mut bridge = Client::open(dir.path().into());
    let mut exchange = |device: &str, action| {
        let request = serde_json::to_string(&Envelope {
            version: VERSION,
            body: action,
        })
        .unwrap();
        let wire = bridge.exchange(device, &request);
        let screen: Envelope<Screen> = serde_json::from_str(&wire).unwrap();
        assert_eq!(screen.version, VERSION);
        assert_eq!(screen.body.error, None);
        screen.body
    };
    let s = send(
        &mut native,
        Action::Create {
            form: Form::default(),
        },
    );
    assert_eq!(s.pending, 1);
    assert_eq!(
        balance_view(&s),
        [
            balance("Ana", "+6.00 CHF", BalanceDirection::Positive),
            balance("Bo", "-6.00 CHF", BalanceDirection::Negative),
            balance("Cy", "0.00 CHF", BalanceDirection::Neutral),
        ]
    );
    let row = &s.expenses[0];
    assert_eq!(row.payer, "Ana");
    assert_eq!(row.description, "Lunch");
    assert_eq!(row.total, "12 CHF");
    assert_eq!(row.participants, ["Ana", "Bo"]);
    assert!(!row.date.is_empty(), "host pre-formats the date label");
    assert_eq!(row.your_share.direction, Direction::Lent);
    assert_eq!(row.your_share.amount, "6.00 CHF");
    assert!(!row.your_share.approximate);
    assert_eq!(s.history[0].actor, "Ana");
    assert_eq!(s.history[0].verb, "Create");
    assert!(s.history[0].pending, "fresh create is pending");
    let version = row.version.clone();
    send(&mut native, Action::Sync);
    let b = exchange("Bo", Action::Sync);
    let shape = |h: &Vec<bc_host::ActivityRow>| {
        h.iter()
            .map(|r| (r.actor.clone(), r.verb.clone(), r.summary.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(shape(&s.history), shape(&b.history));
    assert_eq!(b.device, "Bo");
    assert_eq!(b.expenses[0].your_share.direction, Direction::Owe);
    assert_eq!(b.expenses[0].your_share.amount, "6.00 CHF");
    let update = |amount: &str| Action::Update {
        version: version.clone(),
        form: Form {
            amount: amount.into(),
            ..Form::default()
        },
    };
    send(&mut native, update("15"));
    exchange("Bo", update("18"));
    exchange("Bo", Action::Sync);
    let conflict = send(&mut native, Action::Sync);
    assert!(conflict.balances.is_empty());
    let choices = &conflict.disputes[0].choices;
    let keep = choices
        .iter()
        .find(|c| c.summary.contains("CHF 18"))
        .unwrap()
        .version
        .clone();
    let reviewed = choices.iter().map(|c| c.version.clone()).collect();
    let decision = send(
        &mut native,
        Action::Resolve {
            reviewed,
            keep: Some(keep),
        },
    );
    assert_eq!(decision.expenses[0].form.amount, "18");
    assert_eq!(
        balance_view(&decision)[0],
        balance("Ana", "+9.00 CHF", BalanceDirection::Positive)
    );
    assert_eq!(decision.expenses[0].your_share.amount, "9.00 CHF");
    send(&mut native, Action::Sync);
    let merged = exchange("Bo", Action::Sync);
    assert_eq!(shape(&merged.history), shape(&decision.history));
    exchange(
        "Bo",
        Action::Delete {
            version: merged.expenses[0].version.clone(),
        },
    );
    exchange("Bo", Action::Sync);
    let end = send(&mut native, Action::Sync);
    assert!(end.expenses.is_empty());
    assert_eq!(end.history.len(), 5);
    assert_eq!(
        balance_view(&end),
        [
            balance("Ana", "0.00 CHF", BalanceDirection::Neutral),
            balance("Bo", "0.00 CHF", BalanceDirection::Neutral),
            balance("Cy", "0.00 CHF", BalanceDirection::Neutral),
        ]
    );
    assert!(
        end.history.iter().all(|h| !h.pending),
        "synced history is not pending"
    );
}

#[test]
fn unknown_protocol_does_not_write() {
    let dir = tempdir().unwrap();
    let mut client = Client::open(dir.path().into());
    let bad =
        include_str!("../../../fixtures/create.json").replace("\"version\": 2", "\"version\": 99");
    let response: Envelope<Screen> = serde_json::from_str(&client.exchange("Ana", &bad)).unwrap();
    assert!(response.body.error.is_some());
    assert!(send(&mut client, Action::Refresh).history.is_empty());
}

#[test]
fn equal_split_subsets_round_trip_without_changing_payer() {
    let dir = tempdir().unwrap();
    let mut client = Client::open(dir.path().into());
    let empty = Form::default().with_equal_split([false; 3]);
    let rejected = client.send(Action::Create { form: empty });
    assert!(rejected.error.is_some());
    assert!(rejected.history.is_empty());
    let mut previous = None;
    for mask in 1..=7 {
        let participants = [1, 2, 4].map(|bit| mask & bit != 0);
        let form = Form::default().with_equal_split(participants);
        let action = match previous {
            None => Action::Create { form: form.clone() },
            Some(version) => Action::Update {
                version,
                form: form.clone(),
            },
        };
        let s = send(&mut client, action);
        let row = &s.expenses[0];
        assert_eq!(row.form, form);
        assert!(row.form.is_equal_split());
        assert_eq!(row.form.participants(), participants);
        assert_eq!(row.form.payer, "Ana");
        if mask == 6 {
            assert_eq!(
                balance_view(&s),
                [
                    balance("Ana", "+12.00 CHF", BalanceDirection::Positive),
                    balance("Bo", "-6.00 CHF", BalanceDirection::Negative),
                    balance("Cy", "-6.00 CHF", BalanceDirection::Negative),
                ]
            );
        }
        if mask == 7 {
            assert_eq!(
                balance_view(&s),
                [
                    balance("Ana", "+8.00 CHF", BalanceDirection::Positive),
                    balance("Bo", "-4.00 CHF", BalanceDirection::Negative),
                    balance("Cy", "-4.00 CHF", BalanceDirection::Negative),
                ]
            );
            // 12 split three ways: the payer lents 8.00, others owe 4.00.
            assert_eq!(s.expenses[0].your_share.amount, "8.00 CHF");
            assert!(!s.expenses[0].your_share.approximate);
        }
        previous = Some(row.version.clone());
    }
    let custom = Form {
        ana: "6".into(),
        bo: "6".into(),
        ..Default::default()
    };
    let edited = send(
        &mut client,
        Action::Update {
            version: previous.unwrap(),
            form: custom.clone(),
        },
    );
    assert!(!edited.expenses[0].form.is_equal_split());
    assert_eq!(edited.expenses[0].form, custom);
}

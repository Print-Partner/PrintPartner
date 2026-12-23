//! GRE-2492: a send goes only to the host it was checked against.
use super::*;
use pp_storage::send_queue::NOT_STARTED_ERROR;

fn store(farm: &Farm, key: &str, value: &Value) {
    let changed = farm
        .database()
        .execute(
            "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key=?2",
            rusqlite::params![value.to_string(), key],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

fn moonraker(id: &str, url: &str) -> Value {
    json!({"id": id, "name": format!("{id} host"), "type": "moonraker", "config": {"base_url": url}})
}

const START: &str = "/printer/print/start?filename=a.gcode";

#[tokio::test(flavor = "multi_thread")]
async fn gre_2492_a_send_never_reaches_a_host_it_was_not_checked_against() {
    type Change = fn(&Farm, &str, &str);
    let changes: [(&str, Change); 2] = [
        ("the printer is linked to another host", |farm, old, new| {
            store(
                farm,
                "integrations",
                &json!([moonraker("moon", old), moonraker("other", new)]),
            );
            let fleet = json!([{"id": "p-moon", "name": "Micron", "integration_id": "other"}]);
            store(farm, "printer.fleet", &fleet);
        }),
        ("its host gets another address", |farm, _, new| {
            store(farm, "integrations", &json!([moonraker("moon", new)]));
        }),
    ];
    for (what, change) in changes {
        for start in [false, true] {
            let case = format!("{what}, start={start}");
            let checked = printer(&[(UPLOAD, 201), (START, 200)]);
            let other = printer(&[(UPLOAD, 201), (START, 200)]);
            let farm = Farm::open(checked.url(), &[("q1", start, true)]);
            let worker = farm.worker();
            assert!(
                matches!(farm.send("q1"), Reply::Dispatched { .. }),
                "{case}"
            );
            change(&farm, checked.url(), other.url());

            let sent = worker.run_next().await.unwrap();
            assert_eq!(sent, Some(Sent::Failed(HOST_CHANGED.into())), "{case}");
            assert_eq!(worker.run_next().await.unwrap(), None, "{case}");
            assert!(checked.request_lines().is_empty(), "{case}");
            assert!(other.request_lines().is_empty(), "{case}");
            let (state, error, job, _) = farm.outcome("q1");
            assert_eq!(
                (state.as_str(), error.as_deref(), job.as_str()),
                ("error", Some(HOST_CHANGED), "failed"),
                "{case}"
            );

            // A new Send now checks the new host and sends there, once.
            assert!(
                matches!(farm.send("q1"), Reply::Dispatched { .. }),
                "{case}"
            );
            assert_eq!(worker.run_next().await.unwrap(), Some(Sent::Done), "{case}");
            assert!(checked.request_lines().is_empty(), "{case}");
            assert_eq!(
                other.request_lines().len(),
                1 + usize::from(start),
                "{case}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_2492_a_new_name_or_key_for_the_same_host_does_not_stop_a_send() {
    let printer = printer(&[(UPLOAD, 201)]);
    let farm = Farm::open(printer.url(), &[("q1", false, true)]);
    farm.send("q1");
    let mut host = moonraker("moon", printer.url());
    host["name"] = json!("Renamed");
    host["config"]["api_key"] = json!("synthetic-key");
    store(&farm, "integrations", &json!([host]));
    assert_eq!(farm.worker().run_next().await.unwrap(), Some(Sent::Done));
    assert_eq!(printer.request_lines().len(), 1);
}

/// Turns the stored job into one an older version wrote.
fn forget_host(farm: &Farm) {
    let changed = farm
        .database()
        .execute(
            "UPDATE durable_jobs SET document=json_remove(document,'$.payload.payload.checked_host') WHERE json_type(document,'$.payload.payload.checked_host')='text'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_2492_a_job_stored_without_its_host_settles_unsent_and_can_be_sent_again() {
    let printer = printer(&[(UPLOAD, 201)]);
    let farm = Farm::open(printer.url(), &[("q1", false, true)]);

    // An upgrade restarts the core, which settles a job that had not begun.
    farm.send("q1");
    forget_host(&farm);
    let farm = farm.reopen();
    let worker = farm.worker();
    assert_eq!(worker.run_next().await.unwrap(), None);
    let (state, error, job, _) = farm.outcome("q1");
    assert_eq!(
        (state.as_str(), error.as_deref(), job.as_str()),
        ("error", Some(NOT_STARTED_ERROR), "failed")
    );

    // The worker itself never sends such a job.
    farm.send("q1");
    forget_host(&farm);
    let sent = worker.run_next().await.unwrap();
    assert_eq!(sent, Some(Sent::Failed(HOST_CHANGED.into())));
    assert!(printer.request_lines().is_empty());

    farm.send("q1");
    assert_eq!(worker.run_next().await.unwrap(), Some(Sent::Done));
    assert_eq!(printer.request_lines().len(), 1);
}

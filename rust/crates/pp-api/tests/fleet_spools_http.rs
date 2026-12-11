//! GRE-2226 through the mounted routes `GET /api/v2/spools` and
//! `PUT /api/v2/printers/{id}/loaded-filaments` on a disposable copy of a real
//! SQLite fixture. Spoolman is a fake that counts its reads; nothing outside
//! the process is contacted.
use axum::Router;
use loopback::{ORIGIN, send};
use pp_api::{
    accepted::{AcceptedHttpConfig, InventoryReader, accepted_router},
    printers::printers_router,
};
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
    read_model::stock::{Inventory, InventoryFilament, InventorySpool, SpoolmanIntegration},
};
use serde_json::{Value, json};
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[path = "support/loopback.rs"]
mod loopback;

const DATABASE: &[u8] =
    include_bytes!("../../pp-storage/tests/fixtures/required-units/unchanged.db");
const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    first_user: FirstUserTenant::NewUser,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
};
const COOKIE: &str = "pp_session=required-unit-fixture-secret";
const SLOTS: &str = "/api/v2/printers/p-1/loaded-filaments";

/// Spoolman `sm` holds filament 3 and spools 7 (500.6 g of 1000 g) and 9
/// (weight unknown). Counts reads.
#[derive(Default)]
struct Stock(AtomicUsize);

impl InventoryReader for Stock {
    fn read(
        &self,
        integration: SpoolmanIntegration,
    ) -> Pin<Box<dyn Future<Output = Option<Inventory>> + Send>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let filament = InventoryFilament {
            label: "Acme PLA · Night".into(),
            name: Some("Night".into()),
            vendor: Some("Acme".into()),
            hex: Some("#112233".into()),
            material: Some("PLA".into()),
        };
        let inventory = (integration.id == "sm").then(|| Inventory {
            filaments: [(3, filament)].into(),
            spools: vec![
                InventorySpool {
                    id: 9,
                    filament_id: 3,
                    ..Default::default()
                },
                InventorySpool {
                    id: 7,
                    filament_id: 3,
                    remaining_g: Some(500.6),
                    initial_g: Some(1000.0),
                    location: Some("Shelf A".into()),
                    ..Default::default()
                },
            ],
        });
        Box::pin(std::future::ready(inventory))
    }
}

struct Farm {
    root: PathBuf,
    owner: WriterOwner,
    router: Router,
    stock: Arc<Stock>,
}

impl Farm {
    /// The fixture with Spoolman on, integration `sm`, and printer `p-1`
    /// with two slots.
    fn create() -> Self {
        let root = tempfile::tempdir().unwrap().keep();
        std::fs::write(root.join("print-partner.db"), DATABASE).unwrap();
        let integrations = json!([{"id": "sm", "type": "spoolman", "name": "Shop",
            "config": {"base_url": "http://127.0.0.1:9", "api_key": "disposable-key"}}]);
        let fleet = json!([{"id": "p-1", "name": "Voron", "model": "voron-2.4-350",
            "bed_width_mm": 350, "bed_depth_mm": 350, "margin_mm": 4,
            "max_filament_slots": 2, "loaded_filaments": []}]);
        let sql = rusqlite::Connection::open(root.join("print-partner.db")).unwrap();
        for (key, value) in [
            ("feature_toggles", json!({"spoolman": true}).to_string()),
            ("integrations", integrations.to_string()),
            ("printer.fleet", fleet.to_string()),
        ] {
            sql.execute(
                "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default',?1,?2)",
                [key, value.as_str()],
            )
            .unwrap();
        }
        drop(sql);
        let owner = WriterOwner::open(&root, Limits::default()).unwrap().0;
        let stock = Arc::new(Stock::default());
        let config = AcceptedHttpConfig::new(ORIGIN, "default").unwrap();
        let router = accepted_router(
            config.clone().with_stock(stock.clone()),
            owner.accepted_reads_with_policy(POLICY).unwrap(),
        )
        .merge(printers_router(
            config,
            owner.printer_setup(POLICY).unwrap(),
        ));
        Self {
            root,
            owner,
            router,
            stock,
        }
    }

    async fn spools(&self, cookie: Option<&str>) -> (u16, Value) {
        let (status, body) = send(&self.router, "GET", "/api/v2/spools", None, cookie).await;
        (status.as_u16(), body)
    }

    async fn put(&self, path: &str, body: &Value, cookie: Option<&str>) -> (u16, Value) {
        self.put_text(path, &body.to_string(), cookie).await
    }

    async fn put_text(&self, path: &str, body: &str, cookie: Option<&str>) -> (u16, Value) {
        let (status, body) = send(&self.router, "PUT", path, Some(body), cookie).await;
        (status.as_u16(), body)
    }

    fn fleet(&self) -> String {
        let sql = rusqlite::Connection::open(self.root.join("print-partner.db")).unwrap();
        sql.query_row(
            "SELECT value FROM app_settings WHERE key='printer.fleet'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn stop(self) {
        self.owner.shutdown().unwrap();
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

#[tokio::test]
async fn gre_2226_a_loaded_spool_lists_where_it_is_loaded() {
    let farm = Farm::create();
    let slots = json!({"slots": [{"slot": 2, "spool_id": " spoolman:sm:spool:7 ",
        "filament_color_id": "spoolman:sm:filament:3", "label": "Night"}]});
    let (status, body) = farm.put(SLOTS, &slots, Some(COOKIE)).await;
    let empty = json!({"slot": 1, "filament_color_id": null, "label": "", "spool_id": null});
    let loaded = json!({"slot": 2, "filament_color_id": "spoolman:sm:filament:3",
        "label": "Night", "spool_id": "spoolman:sm:spool:7"});
    let answer = json!({"printer_id": "p-1", "loaded_filaments": [empty, loaded]});
    assert_eq!((status, body), (200, answer));

    let (status, body) = farm.spools(Some(COOKIE)).await;
    let base = |id: u64| {
        json!({"spool_id": format!("spoolman:sm:spool:{id}"), "integration_id": "sm",
            "filament_id": "spoolman:sm:filament:3", "name": "Night", "vendor": "Acme",
            "material": "PLA", "color_hex": "#112233", "remaining_grams": null,
            "initial_grams": null, "location": null, "lot_nr": null, "comment": null,
            "last_used": null, "loaded_on": []})
    };
    let mut seven = base(7);
    seven["remaining_grams"] = json!(500);
    seven["initial_grams"] = json!(1000);
    seven["location"] = json!("Shelf A");
    seven["loaded_on"] = json!([{"printer_id": "p-1", "printer_name": "Voron", "slot": 2}]);
    let expected = json!({"kind": "ready",
        "integrations": [{"id": "sm", "status": "read"}], "spools": [seven, base(9)]});
    assert_eq!((status, body), (200, expected));
    assert_eq!(farm.stock.0.load(Ordering::SeqCst), 1);

    // Clearing the slots leaves every spool unloaded.
    let (status, _) = farm.put(SLOTS, &json!({"slots": []}), Some(COOKIE)).await;
    assert_eq!(status, 200);
    let (_, body) = farm.spools(Some(COOKIE)).await;
    assert!(
        body["spools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|spool| spool["loaded_on"] == json!([]))
    );
    farm.stop();
}

#[tokio::test]
async fn gre_2226_refusals_write_nothing_and_read_no_inventory() {
    let farm = Farm::create();
    let before = farm.fleet();
    let slot = |body: Value| json!({"slots": [body]});
    let anonymous = farm.put(SLOTS, &slot(json!({"slot": 1})), None).await;
    assert_eq!(anonymous.0, 401);
    // A refused credential is answered before a malformed body is.
    for cookie in [None, Some("pp_session=revoked-session")] {
        for body in ["{not json", r#"{"slots": [{"slot": 1, "extra": true}]}"#] {
            let (status, _) = farm.put_text(SLOTS, body, cookie).await;
            assert_eq!(status, 401, "{cookie:?} {body}");
        }
    }
    let (status, problem) = farm.put_text(SLOTS, "{not json", Some(COOKIE)).await;
    assert_eq!((status, &problem["code"]), (400, &json!("invalid_printer")));
    let cases = [
        (SLOTS, slot(json!({"slot": 3})), 400, "invalid_printer"),
        (
            SLOTS,
            slot(json!({"slot": 1, "spool_id": "spoolman:sm:filament:3"})),
            400,
            "invalid_printer",
        ),
        (
            SLOTS,
            json!({"slots": [{"slot": 1}, {"slot": 1}]}),
            400,
            "invalid_printer",
        ),
        (
            SLOTS,
            slot(json!({"slot": 1, "extra": true})),
            400,
            "invalid_printer",
        ),
        (
            "/api/v2/printers/p-9/loaded-filaments",
            slot(json!({"slot": 1})),
            404,
            "printer_not_found",
        ),
    ];
    for (path, body, status, code) in cases {
        let (answered, problem) = farm.put(path, &body, Some(COOKIE)).await;
        assert_eq!(
            (answered, &problem["code"]),
            (status, &json!(code)),
            "{body}"
        );
    }
    assert_eq!(farm.fleet(), before, "a refused write stores nothing");

    assert_eq!(farm.spools(None).await.0, 401);
    assert_eq!(farm.stock.0.load(Ordering::SeqCst), 0);
    farm.stop();
}

#[tokio::test]
async fn gre_2226_module_off_answers_without_reading_inventory() {
    let farm = Farm::create();
    let sql = rusqlite::Connection::open(farm.root.join("print-partner.db")).unwrap();
    sql.execute(
        "UPDATE app_settings SET value='{\"spoolman\":false}' WHERE key='feature_toggles'",
        [],
    )
    .unwrap();
    drop(sql);
    let off = json!({"kind": "module_off", "module": "spoolman", "reason": "turned_off"});
    assert_eq!(farm.spools(Some(COOKIE)).await, (200, off));
    assert_eq!(farm.stock.0.load(Ordering::SeqCst), 0);
    farm.stop();
}

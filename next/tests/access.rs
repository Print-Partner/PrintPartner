use printpartner_next::{
    files::unpack,
    storage::Store,
    web::{Host, router},
};
use reqwest::Client;
use serde_json::{Value, json};
#[tokio::test]
async fn access_local_only_and_private() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let setup = s.start_login(None).unwrap().unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", tcp.local_addr().unwrap());
    let host = Host::new(s, url.clone());
    let task = tokio::spawn(async move { axum::serve(tcp, router(host)).await.unwrap() });
    let client = Client::builder().no_proxy().build().unwrap();
    let post = |path: &str| {
        client
            .post(format!("{url}/api/{path}"))
            .header("x-print-partner", "1")
    };
    let get = |path: &str| client.get(format!("{url}/api/{path}"));
    let cookie = |r: reqwest::Response| {
        r.headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    };
    assert_eq!(get("state").send().await.unwrap().status(), 401);
    let password = printpartner_next::auth::random_key();
    let user = json!({"name":"Desktop","password":password,"setup":setup});
    assert_eq!(
        post("login")
            .header("Origin", "https://example.com")
            .json(&user)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let owner = cookie(post("login").json(&user).send().await.unwrap());
    let pair = post("pair")
        .header("cookie", &owner)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let creds = json!({"name":"Tablet","pair":pair["code"]});
    let tablet = cookie(post("login").json(&creds).send().await.unwrap());
    assert_eq!(
        post("login").json(&creds).send().await.unwrap().status(),
        401
    );
    let state = get("state")
        .header("cookie", &tablet)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(state["state"]["version"], 0);
    assert_eq!(
        post("codex")
            .header("cookie", &owner)
            .json(&json!({"enabled": true}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for (path, input) in [
        ("codex", json!({"enabled":true})),
        ("parts-list/test", json!({})),
        ("nearby/test", json!({"hostname":"studio"})),
        ("nearby/by-driver/bambu", json!({})),
        ("nearby/by-driver/moonraker", json!({})),
        ("nearby/by-driver/prusa_link", json!({"hostname":"studio"})),
        ("printer-address", json!({"endpoint":"http://127.0.0.1"})),
        (
            "identify/by-driver/prusa_link",
            json!({"endpoint":"http://127.0.0.1"}),
        ),
    ] {
        assert_eq!(
            post(path)
                .header("cookie", &tablet)
                .json(&input)
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "{path}"
        );
    }
    let edit =
        json!({"request":"create","base":0,"command":{"op":"create","plan":{"name":"test build"}}});
    assert_eq!(
        post("command")
            .header("cookie", &tablet)
            .json(&edit)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        post("command")
            .header("cookie", &owner)
            .json(&edit)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let assistant = post("assistant-key")
        .header("cookie", &owner)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let key = assistant["key"].as_str().unwrap();
    assert_eq!(
        get("state").bearer_auth(key).send().await.unwrap().status(),
        403
    );
    let me = get("session")
        .header("cookie", &tablet)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(me["device"]["access"], "viewer");
    for path in ["watch/printer", "photo/printer"] {
        assert_eq!(
            post(path)
                .header("cookie", &tablet)
                .json(&json!({"camera":""}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(
        get("watch/printer")
            .header("cookie", &tablet)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        get("activity?range=week")
            .header("cookie", &tablet)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        get("activity?range=any")
            .header("cookie", &owner)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let revoke = format!("revoke/{}", me["device"]["id"].as_str().unwrap());
    assert_eq!(
        post(&revoke)
            .header("cookie", &owner)
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        get("state")
            .header("cookie", &tablet)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let data = get("backup/full")
        .header("cookie", &owner)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let files = unpack(&data, 100000).unwrap();
    assert_eq!(files.len(), 2);
    let raw = std::str::from_utf8(&files["events.json"]).unwrap();
    assert!(raw.contains("test build"));
    for value in [
        &password[..],
        &setup[..],
        key,
        &tablet[8..],
        &owner[8..],
        "Desktop",
        "Tablet",
        "argon2",
    ] {
        assert!(!raw.contains(value))
    }
    let next_password = printpartner_next::auth::random_key();
    let replacement = json!({"current":password,"replacement":next_password});
    let pending = post("pair")
        .header("cookie", &owner)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let invalid = json!({"current":"does not match","replacement":next_password});
    assert_eq!(
        post("password")
            .header("cookie", &owner)
            .json(&invalid)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        get("state")
            .header("cookie", &owner)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        post("password")
            .header("cookie", &owner)
            .json(&replacement)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        get("state")
            .header("cookie", &owner)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        get("state").bearer_auth(key).send().await.unwrap().status(),
        401
    );
    assert_eq!(
        post("login")
            .json(&json!({"name":"Tablet","pair":pending["code"]}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        post("login").json(&user).send().await.unwrap().status(),
        401
    );
    let fresh = cookie(
        post("login")
            .json(&json!({"name":"New desktop","password":next_password}))
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(
        get("state")
            .header("cookie", fresh)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["state"]["version"],
        1
    );
    task.abort();
}

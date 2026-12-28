use super::*;
use hickory_resolver::proto::{
    op::{Message, OpCode, ResponseCode},
    rr::{Record, RecordType, rdata::A},
};
use std::collections::BTreeSet;
use tokio::net::UdpSocket;

#[test]
fn private_addresses_merge_by_origin_with_a_single_limit() {
    let mut list = Candidates::default();
    for ip in [
        Ipv4Addr::LOCALHOST,
        [203, 0, 113, 1].into(),
        [169, 254, 0, 1].into(),
    ] {
        list.add(ip, 80, "outside", true);
        list.add(ip, 7125, "outside", false);
    }
    let local = [192, 168, 1, 32].into();
    list.add(local, 0, "no port", true);
    assert!(list.0.is_empty());
    list.add(local, 80, "Bench\nXL", false);
    list.add(local, 80, "prusa-xl", true);
    list.add(local, 7125, "Bench", false);
    assert_eq!(list.0.len(), 2);
    let printer = &list.0["http://192.168.1.32"];
    assert_eq!(printer.label, "BenchXL");
    assert!(printer.dns && printer.mdns);
    assert!(!list.0["http://192.168.1.32:7125"].dns);
    for n in 1..=99 {
        list.add([10, 1, 0, n].into(), 7125, "Printer", true);
    }
    assert_eq!(list.0.len(), LIMIT);
}

#[test]
fn merged_results_keep_the_service_label_separate_from_the_model_hint() {
    let kind = "_prusalink._tcp.local.";
    let info = mdns_sd::ServiceInfo::new(
        kind,
        "Blue bench",
        "bench.local.",
        "192.168.4.27,203.0.113.90",
        80,
        None,
    )
    .unwrap()
    .as_resolved_service();
    let mut list = Candidates::default();
    list.announcement(kind, &info);
    let local = Ipv4Addr::new(192, 168, 4, 27);
    list.add(local, 80, "prusa-core-one", true);
    assert_eq!(list.0.len(), 1);
    let endpoint = "http://192.168.4.27";
    let merged = &list.0[endpoint];
    assert_eq!(merged.label, "Blue bench");
    assert_eq!(merged.dns_name.as_deref(), Some("prusa-core-one"));
    assert!(merged.mdns && merged.dns);
    list.add(local, 80, "prusa-xl", true);
    assert!(list.0[endpoint].dns_name.is_none());
}

#[test]
fn only_short_names_and_local_resolvers() {
    for name in [
        "printer.example",
        "x/1",
        "x:80",
        "127.0.0.1",
        "-x",
        "x-",
        "12",
        &"y".repeat(64),
    ] {
        assert!(Query::new(Driver::PrusaLink, name).is_err());
    }
    for ns in ["203.0.113.1", "router.invalid", "192.168.0.5:0", "0.0.0.0"] {
        assert!(ns.parse::<PrinterDns>().is_err());
    }
    assert_eq!("192.168.1.1".parse::<PrinterDns>().unwrap().0.port(), 53);
    assert!(Query::new(Driver::Bambu, "").is_err());
    assert!(Query::new(Driver::HomeAssistant, "office").is_err());
    assert!(Query::new(Driver::Manual, "office").is_err());
    let klipper = Query::new(Driver::Moonraker, "").unwrap();
    assert!(klipper.names.is_empty());
    assert_eq!(klipper.mdns, Some("_moonraker._tcp.local."));
    for (driver, port) in [
        (Driver::PrusaLink, 80),
        (Driver::Moonraker, 7125),
        (Driver::Bambu, 8883),
    ] {
        let q = Query::new(driver, "my-printer").unwrap();
        assert_eq!(q.port, port);
        assert_eq!(q.names, ["my-printer"]);
        assert!(q.mdns.is_none());
    }
}

#[tokio::test]
async fn factory_lookup_keeps_replies_when_one_request_times_out() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = socket
        .local_addr()
        .unwrap()
        .to_string()
        .parse::<PrinterDns>()
        .unwrap();
    let mock = tokio::spawn(async move {
        let mut buf = [0; 2048];
        let mut seen = BTreeSet::new();
        while seen.len() < PRUSA_NAMES.len() {
            let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
            let packet = Message::from_vec(&buf[..n]).unwrap();
            let question = packet.queries[0].clone();
            assert_eq!(question.query_type(), RecordType::A);
            let label = question.name.to_ascii().to_lowercase();
            seen.insert(label.clone());
            let mut response = Message::response(packet.metadata.id, OpCode::Query);
            response.queries.push(question.clone());
            match label.as_str() {
                "prusa-core-one." | "prusa-xl." => {
                    let n = if label == "prusa-xl." { 18 } else { 22 };
                    response.add_answer(Record::from_rdata(
                        question.name,
                        30,
                        RData::A(A::new(192, 168, 3, n)),
                    ));
                }
                "prusa-ix." => continue,
                _ => response.metadata.response_code = ResponseCode::NXDomain,
            }
            socket
                .send_to(&response.to_vec().unwrap(), peer)
                .await
                .unwrap();
        }
        seen
    });
    let q = Query::new(Driver::PrusaLink, "").unwrap();
    assert_eq!(q.mdns, Some("_prusalink._tcp.local."));
    let matches = local_dns(
        Some(server),
        q.names,
        Instant::now() + Duration::from_secs(4),
    )
    .await;
    let seen = tokio::time::timeout(Duration::from_secs(2), mock)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seen, PRUSA_NAMES.iter().map(|s| format!("{s}.")).collect());
    assert_eq!(
        matches.records,
        [
            ("prusa-core-one".into(), Ipv4Addr::new(192, 168, 3, 22)),
            ("prusa-xl".into(), Ipv4Addr::new(192, 168, 3, 18)),
        ]
    );
    assert_eq!(matches.warning, Some("Some DNS lookups timed out."));
}

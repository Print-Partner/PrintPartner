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
        list.add(ip, 80, "outside", Source::Dns);
        list.add(ip, 7125, "outside", Source::Mdns);
    }
    let local = [192, 168, 1, 32].into();
    list.add(local, 0, "no port", Source::Dns);
    assert!(list.0.is_empty());
    list.add(local, 80, "Bench\nXL", Source::Mdns);
    list.add(local, 80, "prusa-xl", Source::Dns);
    list.add(local, 7125, "Bench", Source::Mdns);
    assert_eq!(list.0.len(), 2);
    let printer = &list.0["http://192.168.1.32"];
    assert_eq!(printer.label, "BenchXL");
    assert!(printer.dns && printer.mdns);
    assert!(!list.0["http://192.168.1.32:7125"].dns);
    for n in 1..=99 {
        list.add([10, 1, 0, n].into(), 7125, "Printer", Source::Dns);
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
    list.add(local, 80, "prusa-core-one", Source::Dns);
    assert_eq!(list.0.len(), 1);
    let endpoint = "http://192.168.4.27";
    let merged = &list.0[endpoint];
    assert_eq!(merged.label, "Blue bench");
    assert_eq!(merged.dns_name.as_deref(), Some("prusa-core-one"));
    assert!(merged.mdns && merged.dns);
    list.add(local, 80, "prusa-xl", Source::Dns);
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
        assert!(Query::new(Driver::PrusaLink, name, &[]).is_err());
    }
    for ns in ["203.0.113.1", "router.invalid", "192.168.0.5:0", "0.0.0.0"] {
        assert!(ns.parse::<PrinterDns>().is_err());
    }
    assert_eq!("192.168.1.1".parse::<PrinterDns>().unwrap().0.port(), 53);
    assert_eq!(
        Query::new(Driver::Bambu, "", &[]).unwrap().listen,
        Listen::Bambu
    );
    assert!(Query::new(Driver::HomeAssistant, "office", &[]).is_err());
    assert!(Query::new(Driver::Manual, "office", &[]).is_err());
    let klipper = Query::new(Driver::Moonraker, "", &[]).unwrap();
    assert!(klipper.names.is_empty());
    assert_eq!(klipper.listen, Listen::Mdns("_moonraker._tcp.local."));
    for (driver, port) in [
        (Driver::PrusaLink, 80),
        (Driver::Moonraker, 7125),
        (Driver::Bambu, 8883),
    ] {
        let q = Query::new(driver, "my-printer", &[]).unwrap();
        assert_eq!(q.port, port);
        assert_eq!(q.names, ["my-printer"]);
        assert!(q.listen == Listen::DnsOnly);
    }
}

#[test]
fn configured_names_are_opt_in_by_driver_and_never_expand_a_targeted_lookup() {
    for bad in [
        "bambu",
        "manual=studio",
        "prusa_link=studio.example",
        "bambu=192.168.1.5",
        "moonraker=studio:7125",
        "bambu=",
    ] {
        assert!(bad.parse::<PrinterName>().is_err());
    }
    let names = [
        "moonraker=STUDIO",
        "moonraker=studio",
        "bambu=desk",
        "prusa_link=spare",
    ]
    .map(|s| s.parse().unwrap());
    let moon = Query::new(Driver::Moonraker, "", &names).unwrap();
    assert_eq!(moon.names, ["studio"]);
    let prusa = Query::new(Driver::PrusaLink, "", &names).unwrap();
    assert_eq!(prusa.names, [PRUSA_NAMES, &["spare"]].concat());
    let one = Query::new(Driver::Bambu, "only", &names).unwrap();
    assert_eq!(one.listen, Listen::DnsOnly);
    assert_eq!(one.names, ["only"]);
    let mut found = Candidates::default();
    let ip = Ipv4Addr::new(192, 168, 4, 29);
    found.add(
        ip,
        8883,
        "Workshop Mini",
        Source::Ssdp(Some(bambu::Model::H2D)),
    );
    found.add(ip, 8883, "desk", Source::Dns);
    let item = &found.0["https://192.168.4.29:8883"];
    assert_eq!(found.0.len(), 1);
    assert_eq!(item.label, "Workshop Mini");
    assert!(item.ssdp && item.dns && !item.mdns);
    assert_eq!(item.bambu_model, Some(bambu::Model::H2D));
    found.add(ip, 8883, "Another announcement", Source::Ssdp(None));
    found.add(
        ip,
        8883,
        "Workshop Mini",
        Source::Ssdp(Some(bambu::Model::H2D)),
    );
    assert_eq!(found.0["https://192.168.4.29:8883"].bambu_model, None);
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
    let q = Query::new(Driver::PrusaLink, "", &[]).unwrap();
    assert_eq!(q.listen, Listen::Mdns("_prusalink._tcp.local."));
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

use std::sync::Arc;

use risuko_util::sync::Mutex;
use url::Url;

use super::discovery::{
    find_wan_service, keeps_response, location_belongs_to_responder, parse_ssdp_response, ST_WAN_IP,
};
use super::xml::elements;
use super::*;
use std::net::SocketAddrV4;

#[test]
fn a_public_gateway_report_elects_the_external_address() {
    let external = ExternalIp::new();
    let gateway = Ipv4Addr::new(192, 168, 1, 1);
    report_external_address(&external, gateway, Ipv4Addr::new(100, 72, 3, 4));
    report_external_address(&external, gateway, Ipv4Addr::new(10, 0, 0, 2));
    report_external_address(&external, gateway, Ipv4Addr::UNSPECIFIED);
    assert_eq!(external.addresses(), Default::default());
    report_external_address(&external, gateway, Ipv4Addr::new(93, 184, 216, 34));
    assert_eq!(
        external.external_v4(),
        Some(Ipv4Addr::new(93, 184, 216, 34))
    );
    report_external_address(&external, gateway, Ipv4Addr::new(100, 72, 3, 4));
    assert_eq!(
        external.external_v4(),
        Some(Ipv4Addr::new(93, 184, 216, 34))
    );
}

#[test]
fn parse_ssdp_ok() {
    let buf = b"HTTP/1.1 200 OK\r\n\
                CACHE-CONTROL: max-age=1800\r\n\
                LOCATION: http://192.168.1.1:5000/rootDesc.xml\r\n\
                SERVER: test/1.0\r\n\
                ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\
                \r\n";
    let r =
        parse_ssdp_response(buf, SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 1), 1900)).unwrap();
    assert_eq!(r.location.as_str(), "http://192.168.1.1:5000/rootDesc.xml");
}

#[test]
fn parse_rootdesc_finds_service() {
    let xml = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <device>
<deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>
<deviceList>
  <device>
    <deviceType>urn:schemas-upnp-org:device:WANDevice:1</deviceType>
    <deviceList>
      <device>
        <deviceType>urn:schemas-upnp-org:device:WANConnectionDevice:1</deviceType>
        <serviceList>
          <service>
            <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
            <controlURL>/ctl/IPConn</controlURL>
          </service>
        </serviceList>
      </device>
    </deviceList>
  </device>
</deviceList>
  </device>
</root>"#;

    let base = Url::parse("http://192.168.1.1:5000/rootDesc.xml").unwrap();
    let service = find_wan_service(xml, &base).unwrap();
    assert_eq!(
        service.control_url.as_str(),
        "http://192.168.1.1:5000/ctl/IPConn"
    );
    assert_eq!(service.service_type, ST_WAN_IP);

    let elsewhere = xml.replace("/ctl/IPConn", "http://10.0.0.5:8080/ctl");
    assert!(find_wan_service(&elsewhere, &base).is_none());
}

#[test]
fn discovery_only_trusts_locations_on_the_lan_responder() {
    let router = Ipv4Addr::new(192, 168, 1, 1);
    let at = |location: &str, responder| {
        location_belongs_to_responder(&Url::parse(location).unwrap(), responder)
    };
    assert!(at("http://192.168.1.1:5000/rootDesc.xml", router));
    assert!(!at("http://127.0.0.1:8080/x", router));
    assert!(!at("http://192.168.1.2:5000/rootDesc.xml", router));
    assert!(!at("https://192.168.1.1/rootDesc.xml", router));
    assert!(!at("http://router.lan/rootDesc.xml", router));
    assert!(!at(
        "http://8.8.8.8/rootDesc.xml",
        Ipv4Addr::new(8, 8, 8, 8)
    ));
}

#[test]
fn the_default_gateway_has_its_own_cap() {
    let router = Ipv4Addr::new(192, 168, 1, 1);
    let other = Ipv4Addr::new(192, 168, 1, 77);
    assert!(keeps_response(0, 8, router, Some(router)));
    assert!(keeps_response(7, 8, router, Some(router)));
    assert!(!keeps_response(8, 0, router, Some(router)));
    assert!(!keeps_response(0, 8, other, Some(router)));
    assert!(keeps_response(8, 7, other, Some(router)));
    assert!(!keeps_response(0, 8, other, None));
}

struct FakeIgd {
    url: Url,
    owner: Arc<Mutex<Option<(Ipv4Addr, u16)>>>,
    calls: Arc<Mutex<Vec<String>>>,
}

async fn fake_igd(initial: Option<(Ipv4Addr, u16)>) -> FakeIgd {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/ctl", listener.local_addr().unwrap())).unwrap();
    let owner = Arc::new(Mutex::new(initial));
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (o, c) = (owner.clone(), calls.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (o, c) = (o.clone(), c.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let Some(h) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let len = text[..h]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if buf.len() >= h + 4 + len {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let action = [
                    "AddPortMapping",
                    "DeletePortMapping",
                    "GetSpecificPortMappingEntry",
                ]
                .into_iter()
                .find(|a| text.contains(&format!("<u:{a} ")))
                .unwrap_or("");
                c.lock().push(action.to_string());
                let fault = |code: u32| {
                    (
                        "500 Internal Server Error",
                        format!("<UPnPError><errorCode>{code}</errorCode></UPnPError>"),
                    )
                };
                let (status, body) = match action {
                    "AddPortMapping" => {
                        let client = elements(&text, "NewInternalClient")
                            .next()
                            .and_then(|v| v.parse::<Ipv4Addr>().ok());
                        let int_port = elements(&text, "NewInternalPort")
                            .next()
                            .and_then(|v| v.parse::<u16>().ok());
                        let mut g = o.lock();
                        let new = client.zip(int_port);
                        if g.is_some() && *g != new {
                            fault(718)
                        } else {
                            *g = new;
                            ("200 OK", String::new())
                        }
                    }
                    "DeletePortMapping" => {
                        *o.lock() = None;
                        ("200 OK", String::new())
                    }
                    "GetSpecificPortMappingEntry" => match *o.lock() {
                        Some((ip, _)) => (
                            "200 OK",
                            format!("<NewInternalClient>{ip}</NewInternalClient>"),
                        ),
                        None => fault(714),
                    },
                    _ => fault(401),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    FakeIgd { url, owner, calls }
}

fn service(igd: &FakeIgd) -> Service {
    Service {
        control_url: igd.url.clone(),
        service_type: ST_WAN_IP,
    }
}

async fn map(igd: &FakeIgd, ip: Ipv4Addr) -> Result<(), soap::SoapError> {
    service(igd)
        .map(ip, 6881, MapProto::Tcp, Duration::from_secs(3600))
        .await
}

#[tokio::test]
async fn conflict_with_another_host_is_left_alone() {
    let other = (Ipv4Addr::new(192, 168, 1, 50), 6881);
    let igd = fake_igd(Some(other)).await;
    let err = map(&igd, Ipv4Addr::new(192, 168, 1, 10)).await.unwrap_err();
    assert!(err.to_string().contains("another host"), "{err}");
    assert_eq!(*igd.owner.lock(), Some(other));
    assert!(!igd.calls.lock().iter().any(|c| c == "DeletePortMapping"));
}

#[tokio::test]
async fn conflict_with_our_own_stale_mapping_is_reclaimed() {
    let ours = Ipv4Addr::new(192, 168, 1, 10);
    let igd = fake_igd(Some((ours, 7000))).await;
    map(&igd, ours).await.unwrap();
    assert_eq!(*igd.owner.lock(), Some((ours, 6881)));
    let calls = igd.calls.lock().clone();
    assert_eq!(
        calls,
        [
            "AddPortMapping",
            "GetSpecificPortMappingEntry",
            "DeletePortMapping",
            "AddPortMapping"
        ]
    );
}

#[tokio::test]
async fn release_leaves_a_mapping_another_host_now_owns() {
    let other = (Ipv4Addr::new(192, 168, 1, 50), 6881);
    let igd = fake_igd(Some(other)).await;
    service(&igd)
        .release(Ipv4Addr::new(192, 168, 1, 10), 6881, MapProto::Tcp)
        .await;
    assert_eq!(*igd.owner.lock(), Some(other));
    assert_eq!(*igd.calls.lock(), ["GetSpecificPortMappingEntry"]);
}

#[tokio::test]
async fn release_deletes_a_mapping_that_is_still_ours() {
    let ours = Ipv4Addr::new(192, 168, 1, 10);
    let igd = fake_igd(Some((ours, 6881))).await;
    service(&igd).release(ours, 6881, MapProto::Tcp).await;
    assert_eq!(*igd.owner.lock(), None);
    assert_eq!(
        *igd.calls.lock(),
        ["GetSpecificPortMappingEntry", "DeletePortMapping"]
    );
}

#[tokio::test]
async fn release_does_nothing_when_the_mapping_is_gone() {
    let igd = fake_igd(None).await;
    service(&igd)
        .release(Ipv4Addr::new(192, 168, 1, 10), 6881, MapProto::Tcp)
        .await;
    assert_eq!(*igd.calls.lock(), ["GetSpecificPortMappingEntry"]);
}

#[tokio::test]
async fn get_specific_entry_reports_owner_and_absence() {
    let ip = Ipv4Addr::new(10, 0, 0, 7);
    let igd = fake_igd(Some((ip, 6881))).await;
    let got = service(&igd).owner(6881, MapProto::Tcp).await;
    assert_eq!(got.unwrap(), Some(ip));
    *igd.owner.lock() = None;
    let got = service(&igd).owner(6881, MapProto::Tcp).await;
    assert_eq!(got.unwrap(), None);
}

//! A name server for the names of one test.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

const SRV: u16 = 33;
const TXT: u16 = 16;

#[derive(Clone, Default)]
pub struct Zone {
    pub servers: HashMap<String, Vec<(String, u16)>>,
    pub texts: HashMap<String, Vec<String>>,
    /// Answers over UDP say only that they are too long.
    pub too_long: bool,
    /// Every answer is this error.
    pub failing: Option<u8>,
}

impl Zone {
    pub fn new(host: &str, servers: &[(&str, u16)], texts: &[&str]) -> Self {
        let servers = servers
            .iter()
            .map(|(name, port)| ((*name).to_owned(), *port));
        Self {
            servers: [(format!("_mongodb._tcp.{host}"), servers.collect())].into(),
            texts: [(
                host.to_owned(),
                texts.iter().map(|it| (*it).to_owned()).collect(),
            )]
            .into(),
            ..Self::default()
        }
    }
}

pub struct Dns {
    pub addr: SocketAddr,
    /// `SRV name` and `TXT name`, with ` tcp` when asked that way.
    pub asked: Arc<Mutex<Vec<String>>>,
}

pub async fn dns(zone: Zone) -> Dns {
    let (udp, tcp) = loop {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        if let Ok(tcp) = TcpListener::bind(udp.local_addr().unwrap()).await {
            break (udp, tcp);
        }
    };
    let addr = udp.local_addr().unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (zone_too, asked_too) = (zone.clone(), asked.clone());
    tokio::spawn(async move {
        let mut buffer = [0; 1500];
        while let Ok((length, who)) = udp.recv_from(&mut buffer).await {
            let answer = answer(&buffer[..length], &zone_too, &asked_too, false);
            let _ = udp.send_to(&answer, who).await;
        }
    });
    let asked_too = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp.accept().await {
            let length = stream.read_u16().await.unwrap();
            let mut question = vec![0; length as usize];
            stream.read_exact(&mut question).await.unwrap();
            let answer = answer(&question, &zone, &asked_too, true);
            stream.write_u16(answer.len() as u16).await.unwrap();
            stream.write_all(&answer).await.unwrap();
        }
    });
    Dns { addr, asked }
}

fn answer(question: &[u8], zone: &Zone, asked: &Mutex<Vec<String>>, tcp: bool) -> Vec<u8> {
    let (mut at, mut labels) = (12, Vec::new());
    while question[at] != 0 {
        let end = at + 1 + question[at] as usize;
        labels.push(String::from_utf8(question[at + 1..end].to_vec()).unwrap());
        at = end;
    }
    let name = labels.join(".");
    let kind = u16::from_be_bytes([question[at + 1], question[at + 2]]);
    let word = if kind == SRV { "SRV" } else { "TXT" };
    let way = if tcp { " tcp" } else { "" };
    asked.lock().unwrap().push(format!("{word} {name}{way}"));

    let records: Vec<Vec<u8>> = match kind {
        SRV => {
            let servers = zone.servers.get(&name).into_iter().flatten();
            servers.map(|(host, port)| server(host, *port)).collect()
        }
        TXT => {
            let texts = zone.texts.get(&name).into_iter().flatten();
            texts.map(|text| pieces(text)).collect()
        }
        _ => Vec::new(),
    };
    let cut = zone.too_long && !tcp;
    let code = match zone.failing {
        Some(code) => code,
        None if records.is_empty() && kind == SRV => 3,
        None => 0,
    };
    let count = if cut || code != 0 {
        0
    } else {
        records.len() as u8
    };
    let mut message = question[..at + 5].to_vec();
    message[2] = 0x81 | if cut { 0x02 } else { 0 };
    message[3] = 0x80 | code;
    message[7] = count;
    for data in records.iter().take(count as usize) {
        message.extend_from_slice(&[0xc0, 12]);
        message.extend_from_slice(&kind.to_be_bytes());
        message.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
        message.extend_from_slice(&(data.len() as u16).to_be_bytes());
        message.extend_from_slice(data);
    }
    message
}

fn server(host: &str, port: u16) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 5];
    data.extend_from_slice(&port.to_be_bytes());
    for label in host.split('.') {
        data.push(label.len() as u8);
        data.extend_from_slice(label.as_bytes());
    }
    data.push(0);
    data
}

fn pieces(text: &str) -> Vec<u8> {
    let mut data = Vec::new();
    for piece in text.as_bytes().chunks(20) {
        data.push(piece.len() as u8);
        data.extend_from_slice(piece);
    }
    data
}

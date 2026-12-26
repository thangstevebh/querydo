//! The servers behind a `mongodb+srv` name: two questions, SRV and TXT, to the name servers this
//! computer uses and to no other. The rules for what DNS may say are those of
//! `src/client/options` of the crate `mongodb` 3.11 (Apache-2.0).

use std::collections::HashSet;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use percent_encoding::percent_decode_str;
use qd_core::{ConnectErrorKind, Error, Result};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket, lookup_host};

const TXT: u16 = 16;
const SRV: u16 = 33;
/// The class of names of the internet.
const IN: u16 = 1;
const HEADER: usize = 12;
/// A name server that says nothing gets this long, then the next one is asked.
const PATIENCE: Duration = Duration::from_secs(2);
const ROUNDS: usize = 2;
const RESOLVERS: &str = "/etc/resolv.conf";

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    pub servers: Vec<(String, u16)>,
    pub auth_database: Option<String>,
    pub set_name: Option<String>,
}

/// The servers of `host`. `resolvers` are the name servers to ask instead of this computer's.
pub(crate) async fn servers(host: &str, resolvers: Option<&[SocketAddr]>) -> Result<Found> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let own;
    let resolvers = match resolvers {
        Some(resolvers) => resolvers,
        None => {
            own = own_resolvers().await?;
            &own
        }
    };
    let service = format!("_mongodb._tcp.{host}");
    let mut servers = Vec::new();
    for record in ask(resolvers, &service, SRV).await? {
        let (name, port) = srv(&record).ok_or_else(unreadable)?;
        if !same_domain(&host, &name) {
            return Err(other(format!(
                "DNS names {name} as a server of {host}, which is not in the same domain; querydo \
                 does not connect there"
            )));
        }
        if !servers.contains(&(name.clone(), port)) {
            servers.push((name, port));
        }
    }
    if servers.is_empty() {
        return Err(Error::Connect {
            kind: ConnectErrorKind::Network,
            message: format!("DNS has no servers for {host}; check the host name"),
        });
    }
    let mut found = Found {
        servers,
        ..Found::default()
    };
    let texts = ask(resolvers, &host, TXT).await?;
    if texts.len() > 1 {
        return Err(other(format!(
            "DNS has {} records with options for {host}, and there may be one",
            texts.len()
        )));
    }
    for record in &texts {
        options(&txt(record).ok_or_else(unreadable)?, &mut found)?;
    }
    Ok(found)
}

/// DNS may name the user's database and the replica set, and nothing else: whoever answers for the
/// name must not be able to turn TLS off.
fn options(text: &str, found: &mut Found) -> Result<()> {
    let mut seen = HashSet::new();
    for option in text.split('&').filter(|option| !option.is_empty()) {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        let value = percent_decode_str(value)
            .decode_utf8()
            .map_err(|_| unreadable())?
            .into_owned();
        let known = match name.to_ascii_lowercase().as_str() {
            "authsource" => &mut found.auth_database,
            "replicaset" => &mut found.set_name,
            _ => {
                return Err(other(format!(
                    "DNS sets the option `{name}` for this address, which querydo does not take \
                     from there"
                )));
            }
        };
        if value.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
            return Err(unreadable());
        }
        *known = Some(value);
    }
    Ok(())
}

/// Whether `server` lies in the domain `host` is in, so that DNS cannot send the login elsewhere.
fn same_domain(host: &str, server: &str) -> bool {
    let domain = match host.split('.').count() {
        // A short name is a domain itself: the server must be a name inside it.
        0..3 => host,
        _ => host.split_once('.').map_or(host, |(_, domain)| domain),
    };
    server
        .strip_suffix(domain)
        .is_some_and(|name| name.len() > 1 && name.ends_with('.'))
}

async fn own_resolvers() -> Result<Vec<SocketAddr>> {
    let unknown = |why: String| Error::Connect {
        kind: ConnectErrorKind::Network,
        message: format!("cannot tell which name servers this computer uses: {why}"),
    };
    let text =
        std::fs::read_to_string(RESOLVERS).map_err(|err| unknown(format!("{RESOLVERS}: {err}")))?;
    let mut found = Vec::new();
    for server in name_servers(&text) {
        // Not parsed as an address: `fe80::1%en0` names a network of this computer.
        if let Ok(addresses) = lookup_host((server, 53)).await {
            found.extend(addresses);
        }
    }
    if found.is_empty() {
        return Err(unknown(format!("{RESOLVERS} names none")));
    }
    Ok(found)
}

fn name_servers(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        (words.next()? == "nameserver").then(|| words.next())?
    })
}

/// The records of `kind` at `name`, none when the name has none.
async fn ask(resolvers: &[SocketAddr], name: &str, kind: u16) -> Result<Vec<Record>> {
    let mut failure = None;
    for _ in 0..ROUNDS {
        for &resolver in resolvers {
            match tokio::time::timeout(PATIENCE, ask_one(resolver, name, kind)).await {
                Ok(Ok(Answer::Records(records))) => return Ok(records),
                Ok(Ok(Answer::Failed(code))) => failure = Some(format!("error {code}")),
                Ok(Err(err)) => failure = Some(err.to_string()),
                Err(_) => failure = Some("no answer".to_owned()),
            }
        }
    }
    let why = failure.unwrap_or_else(|| "there is no name server to ask".to_owned());
    Err(Error::Connect {
        kind: ConnectErrorKind::Network,
        message: format!("DNS did not say which servers {name} has: {why}"),
    })
}

enum Answer {
    Records(Vec<Record>),
    /// The code of a name server that cannot tell.
    Failed(u8),
}

/// A record's data, with the message it came in: names point back into it.
struct Record {
    message: Vec<u8>,
    start: usize,
    end: usize,
}

async fn ask_one(resolver: SocketAddr, name: &str, kind: u16) -> io::Result<Answer> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "an answer that is not DNS");
    let mut id = [0; 2];
    SystemRandom::new()
        .fill(&mut id)
        .map_err(|_| io::Error::other("this computer gave no random bytes"))?;
    let question = question(id, name, kind)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "this is not a host name"))?;
    let any = if resolver.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(any).await?;
    socket.connect(resolver).await?;
    socket.send(&question).await?;
    let mut message = vec![0; 4096];
    let length = loop {
        let length = socket.recv(&mut message).await?;
        // Anyone can send to this port; only the answer to this question counts.
        if answers(&message[..length], &question) {
            break length;
        }
    };
    message.truncate(length);
    let truncated = message[2] & 0x02 != 0;
    if truncated {
        message = over_tcp(resolver, &question).await?;
        if !answers(&message, &question) {
            return Err(bad());
        }
    }
    match message[3] & 0x0f {
        // 3 is a name that does not exist.
        0 | 3 => Ok(Answer::Records(
            records(message, question.len(), kind).ok_or_else(bad)?,
        )),
        code => Ok(Answer::Failed(code)),
    }
}

async fn over_tcp(resolver: SocketAddr, question: &[u8]) -> io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect(resolver).await?;
    let mut framed = (question.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(question);
    stream.write_all(&framed).await?;
    let mut message = vec![0; stream.read_u16().await? as usize];
    stream.read_exact(&mut message).await?;
    Ok(message)
}

/// `None` when `name` cannot be written as a DNS name.
fn question(id: [u8; 2], name: &str, kind: u16) -> Option<Vec<u8>> {
    let mut question = id.to_vec();
    // One question, and the name server is to ask the others itself.
    for number in [0x0100_u16, 1, 0, 0, 0] {
        question.extend_from_slice(&number.to_be_bytes());
    }
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        question.push(label.len() as u8);
        question.extend_from_slice(label.as_bytes());
    }
    question.push(0);
    if question.len() - HEADER > 255 {
        return None;
    }
    question.extend_from_slice(&kind.to_be_bytes());
    question.extend_from_slice(&IN.to_be_bytes());
    Some(question)
}

/// Whether `message` is an answer that repeats `question`.
fn answers(message: &[u8], question: &[u8]) -> bool {
    message.len() >= question.len()
        && message[..2] == question[..2]
        && message[2] & 0x80 != 0
        && message[4..6] == question[4..6]
        && message[HEADER..question.len()].eq_ignore_ascii_case(&question[HEADER..])
}

fn records(message: Vec<u8>, mut at: usize, kind: u16) -> Option<Vec<Record>> {
    let count = short(&message, 6)?;
    let mut found = Vec::new();
    for _ in 0..count {
        at = name(&message, at)?.1;
        let (this, class, length) = (
            short(&message, at)?,
            short(&message, at + 2)?,
            short(&message, at + 8)? as usize,
        );
        let start = at + 10;
        at = start + length;
        if at > message.len() {
            return None;
        }
        // An alias comes with the records it leads to.
        if this == kind && class == IN {
            found.push((start, at));
        }
    }
    let records = found.into_iter().map(|(start, end)| Record {
        message: message.clone(),
        start,
        end,
    });
    Some(records.collect())
}

fn short(message: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        message.get(at..at + 2)?.try_into().ok()?,
    ))
}

/// A name, lower case and without the dot at its end, and where the next field is.
fn name(message: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut next = None;
    let mut jumps = 0;
    loop {
        let length = *message.get(at)? as usize;
        match length & 0xc0 {
            0 if length == 0 => {
                return Some((labels.join("."), next.unwrap_or(at + 1)));
            }
            0 => {
                let label = message.get(at + 1..at + 1 + length)?;
                labels.push(std::str::from_utf8(label).ok()?.to_ascii_lowercase());
                at += 1 + length;
            }
            // The rest of the name is written somewhere else.
            0xc0 => {
                next.get_or_insert(at + 2);
                at = (short(message, at)? & 0x3fff) as usize;
                jumps += 1;
                if jumps > 32 {
                    return None;
                }
            }
            _ => return None,
        }
    }
}

/// Priority and weight come first and count for nothing here: the server set says who is primary.
fn srv(record: &Record) -> Option<(String, u16)> {
    let port = short(&record.message, record.start + 4)?;
    let (name, end) = name(&record.message, record.start + 6)?;
    (end == record.end && !name.is_empty()).then_some((name, port))
}

/// The strings of a TXT record are one text cut into pieces of 255 bytes.
fn txt(record: &Record) -> Option<String> {
    let mut data = &record.message[record.start..record.end];
    let mut text = Vec::new();
    while let Some((&length, rest)) = data.split_first() {
        let (piece, rest) = rest.split_at_checked(length as usize)?;
        text.extend_from_slice(piece);
        data = rest;
    }
    String::from_utf8(text).ok()
}

fn unreadable() -> Error {
    other("querydo cannot read what DNS says of this address")
}

fn other(message: impl Into<String>) -> Error {
    Error::Connect {
        kind: ConnectErrorKind::Other,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_must_be_in_the_domain_of_the_address() {
        for (host, server, same) in [
            (
                "cluster0.ab1cd.example.net",
                "shard-00.ab1cd.example.net",
                true,
            ),
            ("cluster0.ab1cd.example.net", "a.b.ab1cd.example.net", true),
            (
                "cluster0.ab1cd.example.net",
                "shard-00.other.example.net",
                false,
            ),
            (
                "cluster0.ab1cd.example.net",
                "shard-00xab1cd.example.net",
                false,
            ),
            ("cluster0.ab1cd.example.net", "ab1cd.example.net", false),
            ("cluster0.ab1cd.example.net", ".ab1cd.example.net", false),
            ("cluster0.ab1cd.example.net", "evil.com", false),
            ("example.net", "db1.example.net", true),
            ("example.net", "example.net", false),
            ("example.net", "db1.net", false),
            ("mongo", "db1.mongo", true),
            ("mongo", "mongo", false),
        ] {
            assert_eq!(same_domain(host, server), same, "{host} {server}");
        }
    }

    #[test]
    fn dns_sets_two_options_and_no_other() {
        let read = |text: &str| {
            let mut found = Found::default();
            options(text, &mut found).map(|()| (found.auth_database, found.set_name))
        };
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(
            read("authSource=admin&replicaSet=atlas-1-shard-0").unwrap(),
            (some("admin"), some("atlas-1-shard-0"))
        );
        assert_eq!(read("").unwrap(), (None, None));
        assert_eq!(read("AUTHSOURCE=%24external").unwrap().0, some("$external"));
        for text in ["tls=false", "loadBalanced=true", "authSource=a&tls=false"] {
            let said = read(text).unwrap_err().to_string();
            assert!(said.contains("DNS sets the option"), "{said}");
        }
        for text in [
            "authSource",
            "authSource=",
            "authSource=a&authsource=b",
            "replicaSet=%ff",
        ] {
            assert!(read(text).is_err(), "{text}");
        }
    }

    #[test]
    fn name_servers_come_from_their_lines_only() {
        let text = "# nameserver 9.9.9.9\nsearch lan\nnameserver 192.168.1.5\n\
                    \tnameserver   fe80::1%en0  \nnameserver\noptions ndots:1\n";
        assert_eq!(
            name_servers(text).collect::<Vec<_>>(),
            ["192.168.1.5", "fe80::1%en0"]
        );
    }

    fn answer(question: &[u8], records: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut message = question.to_vec();
        message[2] |= 0x80;
        message[7] = records.len() as u8;
        for (kind, data) in records {
            message.extend_from_slice(&[0xc0, HEADER as u8]);
            message.extend_from_slice(&kind.to_be_bytes());
            message.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
            message.extend_from_slice(&(data.len() as u16).to_be_bytes());
            message.extend_from_slice(data);
        }
        message
    }

    #[test]
    fn records_are_read_through_an_alias_and_short_names() {
        let question = question([1, 2], "_mongodb._tcp.c0.example.net", SRV).unwrap();
        // `DB1`, then the name inside the question from `example` on.
        let at = HEADER + "_mongodb._tcp.c0.".len();
        let server = [&[0, 0, 0, 0, 0x69, 0x89, 3][..], b"DB1", &[0xc0, at as u8]].concat();
        let message = answer(&question, &[(5, vec![0xc0, at as u8]), (SRV, server)]);
        assert!(answers(&message, &question));
        let found = records(message, question.len(), SRV).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(srv(&found[0]), Some(("db1.example.net".to_owned(), 27017)));
    }

    #[test]
    fn a_text_in_pieces_is_one_text() {
        let question = question([1, 2], "c0.example.net", TXT).unwrap();
        let read = |data: &[u8]| {
            let message = answer(&question, &[(TXT, data.to_vec())]);
            txt(&records(message, question.len(), TXT).unwrap()[0])
        };
        assert_eq!(
            read(b"\x05authS\x07ource=a").as_deref(),
            Some("authSource=a")
        );
        assert_eq!(read(b"").as_deref(), Some(""));
        assert_eq!(read(b"\x09short"), None);
    }

    #[test]
    fn answers_to_other_questions_and_broken_ones_are_dropped() {
        let asked = question([1, 2], "c0.example.net", TXT).unwrap();
        let good = answer(&asked, &[]);
        assert!(answers(&good, &asked));
        assert!(!answers(&asked, &asked), "a question is no answer");
        assert!(!answers(
            &answer(&question([1, 3], "c0.example.net", TXT).unwrap(), &[]),
            &asked
        ));
        assert!(!answers(
            &answer(&question([1, 2], "c1.example.net", TXT).unwrap(), &[]),
            &asked
        ));
        assert!(!answers(&good[..HEADER], &asked));
        assert!(!answers(b"", &asked));

        let cut = answer(&asked, &[(TXT, vec![5; 6])]);
        assert!(records(cut[..cut.len() - 1].to_vec(), asked.len(), TXT).is_none());
        // A name that points at itself.
        let mut endless = asked.clone();
        endless[2] |= 0x80;
        endless[7] = 1;
        endless.extend_from_slice(&[0xc0, asked.len() as u8]);
        assert!(records(endless, asked.len(), TXT).is_none());
    }

    #[test]
    fn what_is_no_name_is_not_asked_for() {
        assert!(question([0, 0], "a..b", SRV).is_none());
        assert!(question([0, 0], "", SRV).is_none());
        assert!(question([0, 0], &"a".repeat(64), SRV).is_none());
        assert!(question([0, 0], &["abcdefgh"; 40].join("."), SRV).is_none());
        assert!(question([0, 0], &"a".repeat(63), SRV).is_some());
    }
}

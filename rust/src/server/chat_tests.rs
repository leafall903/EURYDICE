//! Channel routing and text boundaries. Design reference only: OpenWatch Team
//! (2026), internal/lobby/handlers/chat.go and chatwords.go,
//! LicenseRef-OpenWatch-Snapshot-1.0. All accounts and messages are synthetic.
use super::*;
use crate::{
    jam_cipher::Jam,
    jam_framing::{self, FrameReader},
    lobby_chat::{CHAT_MEMBERS, CHAT_OUT, CHAT_POST},
    lobby_login::{LOGIN_MESSAGE, OUT_CONNECT},
    lobby_presence::FRIENDS,
    lobby_session_sim_tests::handshake,
    match_handoff::{CHAT_IN, Handoff, party_channel},
};
use orpheus_lobby::lobby_social::{
    FRIENDS_OUT, REQ_WHISPER, WHISPER_ACK, WHISPER_RECEIVED, read_id16,
};
use serde::Deserialize;
use std::{io::Read, net::TcpStream};

#[derive(Deserialize)]
struct Contract {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    input: Input,
    expected: Expected,
}

#[derive(Deserialize)]
struct Input {
    general: String,
    r#match: String,
    other_channel: String,
    party: String,
    whisper: String,
    match_id: [u64; 2],
    flags: u64,
    multibyte: String,
    repeat: usize,
}

#[derive(Deserialize)]
struct Expected {
    general_members: usize,
    match_members: usize,
    general_kind: i64,
    match_kind: i64,
    general_recipients: Vec<String>,
    match_recipients: Vec<String>,
    party_recipients: Vec<String>,
    whisper_recipients: Vec<String>,
    max_text_bytes: usize,
}

fn contract() -> Contract {
    let c: Contract = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/lobby-text-chat-v1.json"
    )))
    .unwrap();
    assert_eq!(c.schema_version, 1);
    assert_eq!(c.case_id, "lobby-text-chat-v1");
    assert_eq!(c.target_build, 104319);
    c
}

fn post(channel: &Fields, text: &str, flags: u64) -> LobbyMessage {
    (
        CHAT_OUT,
        CHAT_POST,
        Fields::from([
            (0x78, Value::Struct(channel.clone())),
            (0x90, Value::String(text.to_owned())),
            (0xb8, Value::Unsigned(flags)),
        ]),
    )
}

#[test]
fn post_reader_limits_utf8_bytes_without_truncating_the_last_scalar() {
    // The transport bounds an entire JAM payload at 1 MiB. The much smaller
    // per-post limit belongs to ChatRequest::read, after string decoding.
    let Contract {
        input, expected, ..
    } = contract();
    let general = general_channel();
    let short = input.multibyte.repeat(input.repeat);
    let limit = format!(".{short}");
    let over = format!("..{short}");
    assert_eq!(short.len() + 1, expected.max_text_bytes);
    assert_eq!(limit.len(), expected.max_text_bytes);
    assert_eq!(over.len(), expected.max_text_bytes + 1);
    assert!(over.chars().count() < expected.max_text_bytes);
    for text in [&input.general, &short, &limit] {
        let request = post(&general, text, input.flags);
        let Some((
            channel,
            ChatRequest::Post {
                text: accepted,
                flags,
            },
        )) = ChatRequest::read(&request)
        else {
            panic!("valid {}-byte post was dropped", text.len());
        };
        assert_eq!(channel, &general);
        assert_eq!(accepted, text.as_str());
        assert_eq!(flags, input.flags);
        let (_, id, fields) = lobby_chat::post(
            channel.clone(),
            lobby_chat::member(Fields::new()),
            accepted,
            flags,
        );
        assert_eq!(id, 20400);
        assert_eq!(fields[&0x100], Value::String(text.clone()));
    }
    for text in [over.as_str(), "", " \t\u{3000}"] {
        assert!(ChatRequest::read(&post(&general, text, input.flags)).is_none());
    }
    for absent in [0x78, 0x90, 0xb8] {
        let mut malformed = post(&general, &input.general, input.flags);
        malformed.2.remove(&absent);
        assert!(ChatRequest::read(&malformed).is_none());
    }
}

// Use the normal lobby consumers without running a background login loop.
// All profile paths are below the test directory. Only schemas and content
// are read from the prepared runtime.
fn lobby(state: &Path) -> Lobby {
    let runtime = PathBuf::from(std::env::var_os("ORPHEUS_RUNTIME_DIR").expect("104319 runtime"));
    let data = runtime.join("data");
    let templates = RetailTemplates::load(data.join("retail_templates.json")).unwrap();
    let items = Arc::new(ItemDb::load(&data).unwrap());
    let collection = Collection::new(&templates, items).unwrap();
    let accounts = Arc::new(Accounts::new(state.join("profiles"), state.join("seed")).unwrap());
    let mut router: HashMap<Opcode, Vec<HandlerFn>> = HashMap::new();
    for entry in inventory::iter::<RouteEntry> {
        router.entry(entry.opcode).or_default().push(entry.handler);
    }
    Lobby {
        signing_key: [0; 64],
        ticket_store: Arc::new(orpheus_bnet::ticket_store::TicketStore::new()),
        schemas: Schemas::load(data.join("schemas_174.json")).unwrap(),
        lootbox: LootBoxEngine::new(&collection),
        collection,
        presence: Presence::new(&templates).unwrap(),
        ranked: Ranked::new(&templates).unwrap(),
        arcade: Arcade::load(data.join("arcade_cards_174.json"), &templates).unwrap(),
        queues: QueueCatalog::load(data.join("game_queues_174.json")).unwrap(),
        modes: Default::default(),
        celebrations: Celebrations::load(&data, &templates).unwrap(),
        templates,
        published_events: Arc::new(PublishedEvents::load(state).unwrap()),
        extra_skins: Vec::new(),
        assets: SceneAssets::load(&runtime).unwrap(),
        maps: MapCatalog::load(data.join("game_maps_174.json")).unwrap(),
        workshop_names: Arc::new(workshop_scripts::load_names(&data).unwrap()),
        custom_settings: state.join("custom-settings"),
        first_scene: Mutex::new(None),
        local: accounts.get("Alpha").unwrap(),
        accounts,
        active: Mutex::default(),
        social: Mutex::default(),
        custom_rooms: Mutex::default(),
        game: Arc::new(
            GameService::bind(
                (Ipv4Addr::LOCALHOST, 0).into(),
                Arc::new(Schemas::load(data.join("game_schemas_174.json")).unwrap()),
            )
            .unwrap(),
        ),
        public_game_host: String::new(),
        #[cfg(feature = "lua-mods")]
        mod_host: None,
        router,
    }
}

const WALL: u64 = 123456;
const TIMEOUT: Duration = Duration::from_secs(10);
const GROUPS: [u32; 5] = [OUT_CONNECT, CHAT_OUT, CHAT_IN, FRIENDS_OUT, FRIENDS];

struct Peer<'a> {
    client: TcpStream,
    tx: Jam,
    reader: FrameReader,
    session: LobbySession<'a>,
    lease: LoginLease<'a>,
    login: PreparedLogin,
}

fn send(client: &mut TcpStream, tx: &mut Jam, schemas: &Schemas, (crc, id, fields): &LobbyMessage) {
    let wire = GROUPS.iter().position(|g| g == crc).unwrap() as u8 + 1;
    let mut payload = schemas.header(*crc, wire, *id).unwrap();
    payload.extend(schemas.encode(*crc, *id, fields).unwrap());
    jam_framing::send_frame(client, tx, &payload).unwrap();
}

impl<'a> Peer<'a> {
    fn connect(lobby: &'a Lobby, seq: u32, name: &str) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(TIMEOUT)).unwrap();
        client.set_write_timeout(Some(TIMEOUT)).unwrap();
        client.set_nodelay(true).unwrap();
        let (server, _) = listener.accept().unwrap();
        let (mut session, (mut tx, rx)) = thread::scope(|scope| {
            let client_side = scope.spawn(|| handshake(&mut client));
            let session = LobbySession::accept(
                server,
                seq,
                &lobby.signing_key,
                &lobby.accounts,
                &lobby.schemas,
            )
            .unwrap()
            .unwrap();
            (session, client_side.join().unwrap())
        });
        let mut announcement = vec![0, 0];
        announcement.extend_from_slice(&(GROUPS.len() as u32).to_le_bytes());
        for group in GROUPS {
            announcement.extend_from_slice(&group.to_le_bytes());
        }
        jam_framing::send_frame(&mut client, &mut tx, &announcement).unwrap();
        send(
            &mut client,
            &mut tx,
            &lobby.schemas,
            &(
                OUT_CONNECT,
                LOGIN_MESSAGE,
                Fields::from([(0x78, Value::String(name.to_owned()))]),
            ),
        );
        let LoginRequest::Prepared(login) = session
            .prepare_login(&lobby.accounts, || panic!("named login required"))
            .unwrap()
        else {
            panic!("login rejected");
        };
        assert_eq!(login.account.name, name);
        let lease = LoginLease::new(
            lobby,
            &login,
            WALL,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::LOCALHOST,
        );
        Self {
            client,
            tx,
            reader: FrameReader::new(rx),
            session,
            lease,
            login,
        }
    }

    fn request(&mut self, message: LobbyMessage) {
        let lobby = self.lease.lobby;
        send(&mut self.client, &mut self.tx, &lobby.schemas, &message);
        self.session
            .transport_mut()
            .set_deadline(Some(Instant::now() + TIMEOUT));
        let decoded = self.session.receive_message().unwrap().unwrap();
        assert_eq!((decoded.0, decoded.1), (message.0, message.1));
        for (off, value) in &message.2 {
            assert_eq!(&decoded.2[off], value, "request field {off:#x}");
        }
        let opcode =
            Opcode::from_value((u64::from(decoded.0) << 32) | u64::from(decoded.1)).unwrap();
        let handlers = &lobby.router[&opcode];
        assert!(!handlers.is_empty());
        let mut ctx = LobbyCtx {
            lobby,
            lease: &mut self.lease,
            session: &mut self.session,
            login: &self.login,
            wall_time: WALL,
            events: &[],
            browser_init: &mut false,
        };
        for handler in handlers {
            handler(&mut ctx, &decoded).unwrap();
        }
    }

    // Drain both production queues, then append a control frame. Seeing it
    // proves that all prior sends have arrived, including the empty case.
    fn drain(&mut self, now: Instant) -> Vec<LobbyMessage> {
        let transport = self.session.transport_mut();
        transport.set_deadline(Some(Instant::now() + TIMEOUT));
        self.lease.poll_chat(transport, now).unwrap();
        social::poll_social_tick(
            self.lease.lobby,
            self.login.identity.account_lo,
            &self.lease.replaced,
            &self.lease.social_incoming,
            transport,
            now,
            WALL,
        )
        .unwrap();
        transport.send(&jam_framing::PONG).unwrap();
        let mut messages = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let n = self.client.read(&mut buffer).unwrap();
            assert!(n > 0);
            for frame in self.reader.feed(&buffer[..n]) {
                if frame == jam_framing::CONNECTED {
                    continue;
                }
                if frame == jam_framing::PONG {
                    return messages;
                }
                let crc = GROUPS[usize::from(frame[0]) - 1];
                let schemas = &self.lease.lobby.schemas;
                let (id, body) = schemas.split(crc, &frame).unwrap();
                messages.push((crc, id, schemas.decode(crc, id, body, true).unwrap()));
            }
        }
    }
}

fn sender_id(member: &Value) -> [u64; 2] {
    let Value::Struct(member) = member else {
        panic!("missing member")
    };
    let Value::Struct(record) = &member[&0] else {
        panic!("missing record")
    };
    read_id16(&record[&0]).unwrap()
}

fn members(peer: &mut Peer<'_>, channel: &Fields, now: Instant, expected: &[String]) {
    peer.request((
        CHAT_OUT,
        CHAT_MEMBERS,
        Fields::from([(0x78, Value::Struct(channel.clone()))]),
    ));
    let replies = peer.drain(now);
    let [(CHAT_IN, 20401, fields)] = replies.as_slice() else {
        panic!("unexpected member list {replies:?}")
    };
    assert_eq!(fields[&0x78], Value::Struct(channel.clone()));
    let Value::Array(rows) = &fields[&0x90] else {
        panic!("missing members")
    };
    let mut ids: Vec<_> = rows.iter().map(sender_id).collect();
    let mut wanted: Vec<_> = expected
        .iter()
        .map(|name| {
            crate::lobby_login::Identity::for_account(crate::accounts::account_id_for(name))
                .account_id()
        })
        .collect();
    ids.sort_unstable();
    wanted.sort_unstable();
    assert_eq!(ids, wanted);
}

fn post_recipients(
    peers: &mut [Peer<'_>],
    now: Instant,
    sender: usize,
    channel: &Fields,
    text: &str,
    flags: u64,
) -> Vec<String> {
    let from = peers[sender].login.identity.account_id();
    peers[sender].request(post(channel, text, flags));
    let mut recipients = Vec::new();
    for peer in peers {
        for (group, id, fields) in peer.drain(now) {
            assert!(peer.lease.current(), "replaced lease received a post");
            assert_eq!((group, id), (CHAT_IN, 20400));
            assert_eq!(fields[&0x78], Value::Struct(channel.clone()));
            assert_eq!(sender_id(&fields[&0x90]), from);
            assert_eq!(fields[&0x100], Value::String(text.to_owned()));
            assert_eq!(fields[&0x128], Value::Unsigned(flags));
            recipients.push(peer.login.account.name.clone());
        }
    }
    recipients.sort();
    recipients
}

#[test]
#[ignore = "tier:t3a-runtime: requires 104319 lobby schemas and prepared content in ORPHEUS_RUNTIME_DIR"]
fn prepared_posts_members_replacement_party_and_whispers_reach_only_their_recipients() {
    let Contract {
        input, expected, ..
    } = contract();
    let state = tempfile::tempdir().unwrap();
    let lobby = lobby(state.path());
    // Freeze the poll clock before issuing the synthetic seat. No game
    // connection or real match is needed for the channel switch.
    let now = Instant::now();
    let mut peers = vec![
        Peer::connect(&lobby, 1, "Alpha"),
        Peer::connect(&lobby, 2, "Beta"),
        Peer::connect(&lobby, 3, "Gamma"),
    ];
    let general = general_channel();
    let game = match_channel(input.match_id);
    assert_eq!(general[&0x10], Value::Signed(expected.general_kind));
    assert_eq!(game[&0x10], Value::Signed(expected.match_kind));
    let gamma = peers[2].login.identity;
    // Queue while all three are in General. Change only Gamma's seat before
    // polling so the final outgoing channel check must discard its old post.
    peers[0].request(post(&general, &input.general, input.flags));
    peers[2].lease.next_seat_check = now + Duration::from_secs(1);
    peers[2].lease.set_seat(Some(LobbySeat {
        account_lo: gamma.account_lo,
        lobby_session: gamma.session[0],
        handoff: Handoff::new(1, input.match_id).unwrap(),
    }));
    assert!(peers[2].drain(now).is_empty());
    for peer in &mut peers[..2] {
        let received = peer.drain(now);
        let [(CHAT_IN, 20400, fields)] = received.as_slice() else {
            panic!("missing general post during seat switch")
        };
        assert_eq!(fields[&0x100], Value::String(input.general.clone()));
    }
    assert_eq!(expected.general_recipients.len(), expected.general_members);
    assert_eq!(expected.match_recipients.len(), expected.match_members);
    members(&mut peers[0], &general, now, &expected.general_recipients);
    members(&mut peers[2], &game, now, &expected.match_recipients);

    let flags = input.flags;
    let actual = post_recipients(&mut peers, now, 0, &general, &input.general, flags);
    let verify = |wanted: &[String]| actual.as_slice() == wanted;
    let mut wrong = expected.general_recipients.clone();
    wrong[1] = expected.match_recipients[0].clone();
    assert!(!verify(&wrong));
    assert!(verify(&expected.general_recipients), "{actual:?}");
    assert_eq!(
        post_recipients(&mut peers, now, 2, &game, &input.r#match, flags),
        expected.match_recipients
    );

    let mut other_id = input.match_id;
    other_id[1] += 1;
    for (sender, channel) in [(0, &game), (2, &general), (2, &match_channel(other_id))] {
        assert!(
            post_recipients(
                &mut peers,
                now,
                sender,
                channel,
                &input.other_channel,
                flags
            )
            .is_empty()
        );
    }
    let text = format!(".{}", input.multibyte.repeat(input.repeat));
    assert_eq!(text.len(), expected.max_text_bytes);
    assert!(post_recipients(&mut peers, now, 1, &general, &format!(".{text}"), flags).is_empty());
    assert_eq!(
        post_recipients(&mut peers, now, 1, &general, &text, flags),
        expected.general_recipients
    );

    // Keep the old lease and its queues alive to submit an already decoded
    // request after replacement. Even the inner handler must reject it.
    peers.push(Peer::connect(&lobby, 4, "Alpha"));
    assert!(!peers[0].lease.current());
    assert!(peers[3].lease.current());
    assert_eq!(
        peers[0].login.identity.account_id(),
        peers[3].login.identity.account_id()
    );
    assert_ne!(
        peers[0].login.identity.session,
        peers[3].login.identity.session
    );
    assert!(post_recipients(&mut peers, now, 0, &general, &input.other_channel, flags).is_empty());
    peers[0].request((
        CHAT_OUT,
        CHAT_MEMBERS,
        Fields::from([(0x78, Value::Struct(general.clone()))]),
    ));
    assert!(peers[0].drain(now).is_empty());
    members(&mut peers[3], &general, now, &expected.general_recipients);
    for sender in [1, 3] {
        assert_eq!(
            post_recipients(&mut peers, now, sender, &general, &input.general, flags),
            expected.general_recipients
        );
    }

    // Party messages use the social queue across General and Match. The
    // replaced session must not gain the party's permissions by account ID.
    let alpha = peers[3].login.identity;
    let party = {
        let mut social = lobby.social.lock().unwrap();
        let state = &mut social.state;
        let party = state.ensure_solo_party(alpha.account_lo, true);
        state
            .invite_player(alpha.account_lo, gamma.account_lo, WALL)
            .unwrap();
        assert_eq!(
            state.accept_invite(gamma.account_lo, alpha.account_lo, WALL),
            Some(party)
        );
        party_channel(party)
    };
    for sender in [0, 1] {
        assert!(
            post_recipients(&mut peers, now, sender, &party, &input.other_channel, flags)
                .is_empty()
        );
    }
    assert_eq!(
        post_recipients(&mut peers, now, 3, &party, &input.party, flags),
        expected.party_recipients
    );

    let token = 37;
    peers[3].request((
        FRIENDS_OUT,
        REQ_WHISPER,
        Fields::from([
            (0x78, Value::Unsigned(token)),
            (0x80, Value::Struct(gamma.account())),
            (0xa0, Value::String(input.whisper.clone())),
        ]),
    ));
    let mut recipients = Vec::new();
    for (index, peer) in peers.iter_mut().enumerate() {
        let replies = peer.drain(now);
        if index == 3 {
            let [(FRIENDS, WHISPER_ACK, fields)] = replies.as_slice() else {
                panic!("missing whisper ack {replies:?}")
            };
            assert_eq!(fields[&0x78], Value::Unsigned(token));
            assert_eq!(fields[&0x80], Value::Unsigned(0));
            continue;
        }
        for (group, id, fields) in replies {
            assert_eq!((group, id), (FRIENDS, WHISPER_RECEIVED));
            assert_eq!(read_id16(&fields[&0x78]), Some(alpha.account_id()));
            assert_eq!(fields[&0x88], Value::String(input.whisper.clone()));
            recipients.push(peer.login.account.name.clone());
        }
    }
    assert_eq!(recipients, expected.whisper_recipients);
    peers[2].lease.set_seat(None);
}

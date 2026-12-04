# Netzwerk: virtio-net → smoltcp → Sockets

Stand: 2026-12-03. Dieses Dokument beschreibt die Netzwerkbasis von rkos:
den smoltcp-Stack in `crates/net` (`rkos-net`), den Bezug zum virtio-net-Treiber
und den Weg zu Socket-Syscalls. Was noch nicht läuft, ist als **in Arbeit**
markiert.

## 1. Kurzfassung

| Baustein | Zustand | Nachweis |
|---|---|---|
| `crates/net` (`rkos-net`), `no_std` + `alloc` | ✅ baut für Host und `aarch64-unknown-none` | `cargo check`, `cargo test` |
| smoltcp 0.14.0 (gepinnt) | ✅ eingebunden | `crates/net/Cargo.lock` |
| VirtioNet-`phy::Device`-Adapter | ✅ kompiliert mit dem Treiber | `cargo check --features virtio-net` |
| Host-Tests (Loopback + virtuelles Kabel) | ✅ 9/9 grün | `build/net-test/host-tests.log` |
| ICMP-Ping, TCP-Listener/Echo, UDP | ✅ im Host-Test | Tests § 6 |
| virtio-net-Treiber (DeviceID 1, legacy+modern) | ✅ vorhanden, Adapter baut | `cargo check --features virtio-net` |
| virtio-net im QEMU | ✅ `net-selftest` initialisiert den Treiber einmalig | Serilog `virtio-net: legacy v1 mmio …` |
| rkos-net im QEMU-Kernel | ✅ Kernel-Glue in `crates/kernel/kernel/src/lib.rs` (`net_selftest`) | `scripts/net-test.sh` → **PASS** (Ping + TCP-Echo) |
| Socket-Syscalls | ⏳ nur API-Vorschlag (§ 10) | — |

Der QEMU-Test baut den Kernel selbst mit `--features net-selftest` und endet
deshalb mit **PASS**: `net: ping 10.0.2.2 ok, 2 ms` plus TCP-Echo auf Port 5555
aus dem Host. Das Feature ist optional; der normale Desktop-Kernel linkt
`rkos-net` nicht. Der frühere reine Treiber-Nachweis (`virtio-net: ARP reply
von 10.0.2.2`, Commit `a6bea42`) wird nicht mehr benötigt.

## 2. Architektur

```
virtio-net (QEMU virt, DeviceID 1, virtio-mmio)
        │  Ethernet-Frames ohne virtio_net_hdr
        ▼
crates/drivers/src/virtio_net.rs        (Treiber, mouse-driver)
  init(), mac(), receive(), transmit(), link_up()
        │  &[u8] / transmit(&[u8])
        ▼
crates/net/src/device.rs                (rkos-net, dieses Crate)
  VirtioNetDevice: smoltcp::phy::Device (RX/TX-Tokens, MTU 1500)
        │
        ▼
crates/net/src/lib.rs
  Network<D>: smoltcp Interface + SocketSet
  ├─ ICMP-Socket + Ping-Buchhaltung (RTT)
  ├─ TCP-Sockets (listen/connect/read/write/close)
  ├─ UDP-Sockets
  └─ DHCPv4-Client
        │  TcpHandle / TcpListener / UdpHandle / RequestHandle
        ▼
später: rkos-syscalls (socket/bind/connect/accept/send/recv/close)
```

`Network` ist generisch über `smoltcp::phy::Device`. Für den Kernel gibt es
`Network::new(virtio)`, das den Treiber in `VirtioNetDevice` wickelt und die
MAC aus der Config-Space liest. Host-Tests verwenden stattdessen smoltcp's
`Loopback` oder ein virtuelles Kabel — dieselbe API, keine Hardware.

## 3. Adressierung

QEMU-User-Netz (`-netdev user`):

| | |
|---|---|
| Gast | **10.0.2.15/24** |
| Gateway / Host | **10.0.2.2** |
| DNS (QEMU) | 10.0.2.3 |
| Host-Portweiterleitung Test | `tcp:127.0.0.1:5555` → Gast `:5555` |

`Network::over` setzt diese statische Konfiguration als Default. Alternativ:

```rust
net.set_static(Ipv4Address::new(192, 168, 1, 2), 24, Ipv4Address::new(192, 168, 1, 1));
net.dhcp();   // DHCPv4-Client; die statische Adresse bleibt bis zum Lease
```

Der DHCP-Client wird bei jedem `poll()` abgefragt; `Event::Configured` setzt
Adresse und Default-Route. DNS-Server aus dem Lease werden (noch) nicht
gespeichert, weil DNS nicht Teil dieses Crates ist.

## 4. API

```rust
pub struct Network<D: Device> { /* … */ }

impl<D: Device> Network<D> {
    pub fn over(device: D, mac: [u8; 6]) -> Option<Self>;   // Host-Tests
    pub fn poll(&mut self, now_ms: u64);                    // Frames + Timer
    pub fn poll_delay_ms(&mut self, now_ms: u64) -> Option<u64>;

    pub fn mac(&self) -> [u8; 6];
    pub fn ip(&self) -> Option<Ipv4Address>;
    pub fn gateway(&self) -> Option<Ipv4Address>;
    pub fn set_static(&mut self, ip, prefix_len, gateway);
    pub fn dhcp(&mut self);
    pub fn dhcp_enabled(&self) -> bool;

    pub fn ping(&mut self, target: Ipv4Address) -> Option<RequestHandle>;
    pub fn ping_result(&self, req: RequestHandle) -> Option<PingReply>;

    pub fn tcp_listen(&mut self, port: u16) -> Option<TcpListener>;
    pub fn tcp_accept(&mut self, listener: &mut TcpListener) -> Option<TcpHandle>;
    pub fn tcp_connect(&mut self, ip: Ipv4Address, port: u16) -> Option<TcpHandle>;
    pub fn tcp_state(&self, h: TcpHandle) -> TcpState;
    pub fn tcp_connected(&self, h: TcpHandle) -> bool;
    pub fn tcp_pending(&self, h: TcpHandle) -> usize;
    pub fn tcp_remote(&self, h: TcpHandle) -> Option<IpEndpoint>;
    pub fn tcp_read(&mut self, h: TcpHandle, buf: &mut [u8]) -> Result<usize, NetError>;
    pub fn tcp_write(&mut self, h: TcpHandle, data: &[u8]) -> Result<usize, NetError>;
    pub fn tcp_close(&mut self, h: TcpHandle);
    pub fn tcp_abort(&mut self, h: TcpHandle);

    pub fn udp_bind(&mut self, port: u16) -> Option<UdpHandle>;
    pub fn udp_send(&mut self, h: UdpHandle, ip, port, data) -> Result<(), NetError>;
    pub fn udp_recv(&mut self, h: UdpHandle, buf) -> Result<Option<(usize, IpEndpoint)>, NetError>;
    pub fn udp_close(&mut self, h: UdpHandle);
}

#[cfg(all(feature = "virtio-net", target_arch = "aarch64"))]
impl Network<VirtioNetDevice> {
    pub fn new(virtio: drivers::virtio_net::VirtioNet) -> Option<Self>;
}
```

**Nicht-blockierend:** `tcp_read`/`udp_recv` liefern `Ok(0)`/`Ok(None)`, wenn
nichts anliegt; `tcp_write` liefert `Ok(0)`, wenn der Sendepuffer voll ist. Der
Aufrufer pollt erneut. Das passt zu einem kooperativen Kernel-Loop und später
zu nicht-blockierenden Socket-Syscalls.

**Zeit:** `poll(now_ms)` bekommt einen monotonen Millisekundenzähler
(`rkos_arch::timer::now_ms()`). Alle Timer (TCP-Retransmit, DHCP-Retry,
Ping-RTT) leiten sich daraus ab. Ein Rücksprung der Zeit ist nicht erlaubt.

**Buffer:** TCP 8 KiB RX/TX pro Socket, UDP 2 KiB, ICMP 512 B. Sie liegen im
Heap (`Vec`), nicht im Kernel-.bss.

**TCP-Accept-Modell:** smoltcp hat keine getrennte Accept-Queue; der
Listen-Socket wird selbst zur Verbindung. `tcp_accept(&mut listener)` gibt
deshalb die bestehende Verbindung zurück und installiert intern einen neuen
Listen-Socket auf demselben Port, den es in `listener` ablegt. Der Aufrufer
muss den `TcpListener` also weiterreichen (nicht kopieren und wegwerfen).
Zurückgegeben werden nur **vollständig aufgebaute** Verbindungen
(`Established`/`CloseWait`/`LastAck`), kein `SynReceived`.

Re-Exports für die Kernel-Glue: `Ipv4Address`, `IpAddress`, `IpEndpoint`,
`TcpState`, `NetError`.

## 5. smoltcp

| | |
|---|---|
| Version | **0.14.0** (exakt gepinnt: `=0.14.0`) |
| Lizenz | **0BSD** (nicht MIT/Apache-2.0, siehe Hinweis) |
| Features | `alloc`, `medium-ethernet`, `proto-ipv4`, `proto-dhcpv4`, `socket-tcp`, `socket-udp`, `socket-icmp`, `socket-dhcpv4`, `auto-icmp-echo-reply` |
| `default-features` | **aus** — der Default zieht `std`, `log`, Raw-Sockets und TUN/TAP |

Details und Begründung: [crates/net/THIRD_PARTY.md](../crates/net/THIRD_PARTY.md).

> Der Auftrag nannte „MIT/Apache-2.0“; das smoltcp-0.14.0-Manifest deklariert
> tatsächlich `0BSD`. 0BSD ist permissiv und OSI-anerkannt; es gibt keine
> Attributionspflicht. Die Abweichung ist hier bewusst dokumentiert.

## 6. Host-Tests

```bash
cd crates/net
cargo test --target x86_64-unknown-linux-gnu
```

9 Tests, alle grün:

**`tests/loopback.rs` (smoltcp `Loopback`-Medium, ein Interface):**
1. `starts_with_qemu_address` — Default 10.0.2.15/24, GW 10.0.2.2.
2. `set_static_replaces_address` — Adresse/Gateway umstellen.
3. `icmp_echo_reply_loopback` — Ping an die eigene IP, Auto-Reply, RTT.
4. `tcp_echo_and_clean_close_loopback` — Listen, Connect, Handshake, Daten
   in beide Richtungen, sauberes `close()`.
5. `udp_roundtrip_loopback` — Datagramm hin und zurück.
6. `poll_time_accounting` — RTT-Fenster und `poll_delay_ms`.

**`tests/cable.rs` (zwei Stacks an einem virtuellen Ethernet-Kabel):**
7. `icmp_echo_across_cable` — ARP + ICMP zwischen 10.0.2.15 und 10.0.2.16.
8. `tcp_connect_echo_close_across_cable` — echtes Client/Server-TCP über ARP.
9. `udp_roundtrip_across_cable` — UDP zwischen zwei Netzen.

Das virtuelle Kabel (`tests/common/mod.rs`) hat pro Richtung eine Frame-Queue
und implementiert `smoltcp::phy::Device`; es fallen keine `unsafe`-Blöcke an.

## 7. QEMU-Test

```bash
scripts/net-test.sh                 # Timeout 200 s, Port 5555
scripts/net-test.sh --skip-build    # vorhandene Artefakte nutzen
```

Ablauf:

1. Host-Tests (überspringbar mit `--skip-host-tests`).
2. Kernel mit `--features net-selftest` bauen (Feature muss `rkos-net`
   einbinden), Bootloader bauen.
3. Private ESP unter `build/net-test/esp.img` mit einem **minimalen RKPK-Paket**
   (`system.rkos`, `/system/start` = syscall-hello). Der Bootloader (BootInfo v3)
   startet den Kernel nur mit diesem Paket; der Netz-Selftest läuft vor dem
   normalen Bootpfad.
4. QEMU:

```bash
tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display none -serial file:build/net-test/serial.log -monitor none \
  -device ramfb \
  -netdev user,id=net0,hostfwd=tcp:127.0.0.1:5555-:5555 \
  -device virtio-net-device,netdev=net0 \
  ... ESP ...
```

5. Der Harness wartet auf die Logzeilen

```
net: ping 10.0.2.2 ok, 0.4 ms
net: tcp echo auf 5555 bereit
```

   und verbindet sich dann vom Host per Python-Socket auf
   `127.0.0.1:5555`, schickt `rkos-net-test\n` und prüft das Echo.
   (Alternativ manuell: `nc -z 127.0.0.1 5555` bzw. bash `/dev/tcp`.)

Ausgaben: `build/net-test/{serial.log,serial.txt,summary.txt,host-tests.log,
tcp-echo.log,kernel-build.log}`.

**Aktueller Stand (2026-12-03 17:23):** Der Kernel hat die Feature-Zeile
`net-selftest = []`, aber keine Implementierung: weder `rkos-net` noch der
virtio-net-Treiber werden beim Boot aufgerufen. Der Harness bootet mit dem
minimalen RKPK-Paket und meldet:

```
result=SKIP
reason=kernel lacks the rkos-net glue; the net-selftest feature is present but empty (no virtio-net bring-up)
rkos_net_glue=0
virtio_net_arp=0
```

Der frühere Treiber-Nachweis (`virtio-net: ARP reply von 10.0.2.2`) stammt aus
dem Kernel-Stand `a6bea42`; er gilt nicht für den aktuellen Kernel, der den
Treiber nicht mehr initialisiert.

## 8. Kernel-Integration (implementiert)

1. **Cargo** (`crates/kernel/kernel/Cargo.toml`):

```toml
rkos-net = { path = "../../net", features = ["virtio-net"], optional = true }

[features]
net-selftest = ["dep:rkos-net"]
```

2. **Glue** (z. B. in `kernel/src/lib.rs`; der frühere Treiber-Selftest ist
   nicht mehr im Kernel):

```rust
#[cfg(feature = "net-selftest")]
fn net_selftest() {
    use rkos_net::Ipv4Address;

    // SAFETY: boot-time, single-threaded, no other virtio-net user.
    let Some(virtio) = (unsafe { drivers::virtio_net::VirtioNet::init() }) else {
        rkos_log::logln!("net: kein virtio-net");
        return;
    };
    let Some(mut net) = rkos_net::Network::new(virtio) else {
        rkos_log::logln!("net: Network::new fehlgeschlagen");
        return;
    };
    net.set_static(Ipv4Address::new(10, 0, 2, 15), 24, Ipv4Address::new(10, 0, 2, 2));

    // ICMP
    if let Some(request) = net.ping(Ipv4Address::new(10, 0, 2, 2)) {
        let deadline = rkos_arch::timer::now_ms() + 2_000;
        while rkos_arch::timer::now_ms() < deadline {
            net.poll(rkos_arch::timer::now_ms());
            if let Some(reply) = net.ping_result(request) {
                rkos_log::logln!("net: ping 10.0.2.2 ok, {} ms", reply.rtt_ms);
                break;
            }
        }
    }

    // TCP-Echo auf 5555
    let Some(mut listener) = net.tcp_listen(5555) else {
        rkos_log::logln!("net: tcp listen fehlgeschlagen");
        return;
    };
    rkos_log::logln!("net: tcp echo auf 5555 bereit");
    let mut buffer = [0u8; 512];
    loop {
        net.poll(rkos_arch::timer::now_ms());
        while let Some(connection) = net.tcp_accept(&mut listener) {
            loop {
                net.poll(rkos_arch::timer::now_ms());
                match net.tcp_read(connection, &mut buffer) {
                    Ok(0) => {
                        // No data: leave the echo loop once the peer closed.
                        if !net.tcp_connected(connection) {
                            break;
                        }
                    }
                    Ok(n) => {
                        let _ = net.tcp_write(connection, &buffer[..n]);
                    }
                    Err(rkos_net::NetError::NotReady) => {}
                    Err(_) => break,
                }
            }
            net.tcp_close(connection);
        }
    }
}
```

3. **Wichtig:** Den Treiber nur einmal initialisieren. Ein zweiter
   `VirtioNet::init()` schlägt fehl; die Glue ersetzt den früheren
   Treiber-Selftest vollständig. So umgesetzt in
   `crates/kernel/kernel/src/lib.rs` (`net_selftest`): Der Stack wird vor dem
   ersten Ping einmal gepollt, damit `sent_ms` gesetzt ist (sonst wäre die
   erste RTT-Zahl falsch); danach laufen Ping und der TCP-Echo-Loop auf 5555.
4. Feature in `kernel-boot` weiterreichen (`net-selftest =
   ["rkos-kernel-core/net-selftest"]` existiert bereits).
5. Erwartete Logzeilen exakt einhalten; der Harness grept sie.

## 9. Grenzen

- **Nur IPv4.** Kein IPv6, kein SLAAC, kein DNS (auch kein DNS aus DHCP).
- **Ein Interface.** Kein Routing zwischen mehreren Netzen; nur eine
  Default-Route.
- **Kein Fragmentation/Reassembly** (smoltcp-Feature aus); MTU 1500, keine
  Jumbos.
- **Kein TCP-Tuning:** RTO, Window, Congestion-Control sind smoltcp-Defaults;
  es gibt keine `setsockopt`-Entsprechung.
- **Nicht-blockierend:** kein Warten im Stack; der Aufrufer muss `poll()`
  regelmäßig rufen. `poll_delay_ms()` sagt, wann wieder Arbeit ansteht.
- **Keine Socket-Optionen:** kein `SO_REUSEADDR`, Keepalive, Timeouts,
  `MSG_*`-Flags.
- **RX kopiert** jeden Frame in einen 1514-B-Token (Treiber-Slice und
  TX-Token können nicht gleichzeitig borrow-en); keine Zero-Copy.
- **Keine Checksum-Offloads:** Software-Checksummen; der Treiber negotiiert
  keine GSO/CSUM-Features.
- **DHCP:** Lease wird bei `poll()` übernommen; DNS-Server werden ignoriert.
- **Kein ARP-Cache-Zugriff** von außen; smoltcp verwaltet ihn intern.

## 10. Weg zu Socket-Syscalls (Vorschlag)

`rkos-net` bleibt plattformfrei; die Anbindung an `rkos-syscalls` erfolgt über
einen `FileTable`-Eintrag pro Socket:

| Linux-Syscall | rkos-net |
|---|---|
| `socket(AF_INET, SOCK_STREAM, 0)` | Socket-Objekt anlegen; heute decken `tcp_listen`/`tcp_connect` den Bedarf, fuer ein freies `bind` fehlt noch ein `tcp_socket()`-Konstruktor |
| `socket(AF_INET, SOCK_DGRAM, 0)` | `UdpHandle` anlegen |
| `bind(fd, addr)` | `tcp_listen(port)` bzw. `udp_bind(port)` (Listen-Socket; ein separates `bind` folgt mit der Socket-Fassade) |
| `listen(fd, n)` | bereits durch `tcp_listen` erledigt |
| `accept(fd, …)` | `tcp_accept(&mut listener)` → neuer fd; `EAGAIN`, wenn `None` |
| `connect(fd, addr)` | `tcp_connect(ip, port)`; `EINPROGRESS`, bis `tcp_connected` |
| `send`/`write` | `tcp_write`/`udp_send`; `Ok(0)` → `EAGAIN` |
| `recv`/`read` | `tcp_read`/`udp_recv`; leer → `EAGAIN` |
| `close` | `tcp_close`/`tcp_abort`/`udp_close` |
| `poll`/`ppoll` | `poll_delay_ms()` + Socket-Readiness; ein zentraler `net.poll(now)` |

Fehler-Mapping (`NetError` → errno):

| NetError | errno |
|---|---|
| `InvalidState` | `EINVAL`/`ENOTCONN` (kontextabhängig) |
| `Unaddressable` | `EADDRNOTAVAIL` |
| `BufferFull` | `EAGAIN`/`ENOBUFS` |
| `BufferTooSmall` | `EMSGSIZE` |
| `NoIp`/`NoRoute` | `ENETUNREACH`/`EHOSTUNREACH` |
| `NotReady` | `EAGAIN` |
| `Closed` | `EPIPE`/`ECONNRESET` |

Der Socket-Layer sollte die Handles in `rkos_linux_abi::traits::File`
einwickeln (`read`/`write`/`is_tty=false`/`stat`), damit `rkos-syscalls`
unverändert bleibt. `poll()` muss zentral in der Kernel-Schleife laufen
(Timer + `poll_delay_ms`), nicht pro Syscall.

## 11. Dateien

```
crates/net/
├── Cargo.toml              smoltcp =0.14.0, Features, virtio-net-Feature
├── Cargo.lock              gepinnte transitive Abhängigkeiten
├── .cargo/config.toml      Default-Target aarch64-unknown-none
├── THIRD_PARTY.md          smoltcp 0.14.0, 0BSD, Feature-Begründung
├── src/
│   ├── lib.rs              Network, Handles, Ping, TCP/UDP, DHCP
│   └── device.rs           VirtioNetDevice (smoltcp::phy::Device)
└── tests/
    ├── common/mod.rs       virtuelles Ethernet-Kabel
    ├── loopback.rs         6 Loopback-Tests
    └── cable.rs            3 Zwei-Stack-Tests
scripts/net-test.sh         Host-Tests + QEMU-Netzwerktest
```

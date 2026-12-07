# Control APIs of common pro-audio devices

Research date: 2026-12-01. This is a survey to help choose the next Adapters, not a
protocol specification.

Most entries rest on web search results. The linked vendor PDFs were **not read** unless
this document says otherwise. Verify an entry against the primary document before building
on it.

Status values:

- **Vendor**: documented or stated by the manufacturer.
- **Community**: third-party documentation or reverse engineering.
- **Code**: seen in the source of a Bitfocus Companion module. Not verified on hardware.
- **Unclear**: incomplete or conflicting information.

## Amplifiers and loudspeaker processors

| Device | Protocol | Status | Notes |
| --- | --- | --- | --- |
| L-Acoustics LA series | HTTP REST under `/api/`, optional Basic Auth; SNMP | Vendor, Code | [API PDF listed](https://www.l-acoustics.com/result-documentation-center/?choice=LA4X) but could not be downloaded. The [module](https://github.com/bitfocus/companion-module-lacoustics-amplifiers) requires firmware 2.16 or newer. |
| d&b D / xD series | AES70 (native) | [Vendor](https://www.dbaudio.com/global/en/solutions/signal-distribution-and-networking/ocaaes70/) | No Adapter needed. |
| Adamson CS series | AES70 | [Vendor](https://www.prosoundweb.com/adamson-systems-engineering-latest-member-company-in-oca-alliance/), Unclear | AES70 per the manual. Protocol of the XG amplifiers is not named. |
| Dynacord TGX / IPX | AES70 over OMNEO | Vendor | A [community tool](https://github.com/RuegerEvents/dynacord-config) reports that DSP and routing are not exposed on the KFIX30:8. |
| Powersoft | UNICA: HTTPS, port 4843. Canali DSP+D and related: binary UDP, port 1234. Mezzo: UDP, port 8002. SNMP | [Vendor](https://www.powersoft.com/wp-content/uploads/user_guide/PS_UNICA_UG.pdf), Code | Ports 4843 and 1234 come from notes in the [module repository](https://github.com/bitfocus/companion-module-powersoft-amplifiers). Full API documents may need Powersoft support. |
| Lab.gruppen PLM / Lake | Direct Lake Messaging, UDP | [Vendor document, third-party host](https://beetech-inc.com/wp/wp-content/uploads/DLM-Lake-3rd-party-protocol-v3_4.pdf) | Copy is v3.4. Current version unknown. |
| Linea Research M / C series | TIPI, ASCII over TCP or serial | [Vendor](https://linea-research.co.uk/support/downloads/) | V1.04 and a method name list are published. |
| Martin Audio iKON | Tipi, ASCII over TCP or serial | [Vendor](https://martin-audio.com/downloads/userguides/iK42_User_Guide_en.pdf) | Same protocol name as Linea Research. Assumption, unverified: one Adapter may serve both. |
| Meyer Sound Galaxy | OSC and ASCII, TCP or UDP; TCP port 25003 | [Vendor](https://docs.meyersound.com/products/en/programming-guide---galileo-galaxy.html), Code | Programming guide is public. |
| NEXO NXAMP | Text protocol on TCP port 49280 (Yamaha RCP port) | [Vendor documentation on request](https://www.manualslib.com/manual/1812056/Nexo-Nxampmk2-Series.html?page=53), Code | See [Companion findings](bitfocus-companion.md#wire-details). |
| XTA DPA / MC2 Delta | OSC over UDP; serial | [Vendor](https://www.mc2-audio.co.uk/wp-content/uploads/XTA-MC2-OSC-Protocol-Document-version-1.0.pdf) | OSC document dates from 2020. |
| Crown | HiQnet | [Unclear](https://help.harmanpro.com/general-crown-inquiries/third-party-control-of-crown-amplifiers) | Harman statements about third-party support conflict. |

No usable result: EM Acoustics, Outline, KV2 Audio, Alcons Audio. For RCF and
dBTechnologies only the proprietary RDNet protocol turned up.

## Mixing consoles

| Device | Protocol | Status |
| --- | --- | --- |
| Yamaha DM3, DM7, Rivage PM | OSC | [Vendor](https://usa.yamaha.com/files/download/other_assets/5/2234295/DM7_osc_specs_v100_en.pdf) |
| Yamaha CL, QL, TF, DM, Rivage PM | RCP, text over TCP port 49280 | [Community](https://github.com/BrenekH/yamaha-rcp-docs), Code |
| Allen & Heath dLive, Avantis, SQ, Qu, AHM | MIDI over TCP (SQ: port 51325) | Vendor: [dLive](https://www.allen-heath.com/content/uploads/2024/06/dLive-MIDI-Over-TCP-Protocol-V2.0.pdf), [SQ](https://www.allen-heath.com/content/uploads/2023/11/SQ-MIDI-Protocol-Issue5.pdf), [Qu](https://www.allen-heath.com/content/uploads/2023/06/Qu_MIDI_Protocol_V1.9.pdf), see below |
| Allen & Heath CQ | MIDI | Vendor, partly Community |
| Behringer X32 / Midas M32 | OSC over UDP, port 10023 | [Community](https://sites.google.com/site/patrickmaillot/x32), Code |
| Behringer WING | OSC and binary | [Community document](https://sites.google.com/site/patrickmaillot/wing); its author says Music Group approved it |
| DiGiCo SD / Quantum | OSC | Unclear: no complete command list found |
| Avid VENUE S6L | OSC since VENUE 8.2 | [Vendor](https://www.avid.com/resource-center/venue-8-2-adds-osc-support-to-avid-venue-s6l) |
| SSL System T | OSC, Ember+ | [Vendor](https://www.mixonline.com/technology/ssl-brings-osc-to-system-t) |
| Lawo, Studer, Calrec, Tascam Sonicview | Ember+ (Calrec also CSCP) | Vendor |
| Soundcraft Ui | WebSocket | [Community](https://github.com/fmalcher/soundcraft-ui) |
| Soundcraft Si / Vi | HiQnet | Unclear, partial control only |
| PreSonus StudioLive III | Proprietary network protocol | [Community](https://github.com/featherbear/presonus-studiolive-api) |

Open: Midas HD96, SSL Live.

## Allen & Heath in detail

Sources: vendor PDFs (downloaded from allen-heath.com or taken from the `support/`
folder of a Companion module, searched and partly read) and module code. Nothing was
tested on hardware. "Get" means the controller can query the current value.

| Product | Document | TCP port | Covered | Get |
| --- | --- | --- | --- | --- |
| dLive | MIDI over TCP/IP V2.0 | MixRack 51325, TLS 51327; Surface 51328, TLS 51329 | Mutes, faders, sends, assigns, preamp gain/pad/48V, HPF, PEQ, name, colour, scenes, UFX | Yes, including mute, fader, preamp, HPF, PEQ |
| AHM | TCP protocol V1.5 | 51325, TLS 51327 | Mutes, levels, sends, trim, preamp gain/pad/48V | Yes |
| Avantis | MIDI TCP V1.0 file (text says firmware V1.10) | 51325 | Similar to dLive | Only name and colour found; a newer document was not checked |
| SQ | MIDI protocol Issue 5 | 51325 | Mutes, levels, pan, assigns, scenes, soft keys; no preamp found | Yes, mute, level, pan, assign |
| Qu-16/24/32/Pac/SB | Qu MIDI protocol V1.9 | 51325, one connection only | Mix parameters | System state request |
| Qu-5/6/7 | Qu MIDI protocol Issue 2 | 51325 | Mix parameters; no preamp found | Yes |
| CQ | Vendor document not checked | 51325 (module) | NRPN messages (module) | Module queries mutes |
| DT168 | None; [observed protocol](https://github.com/bitfocus/companion-module-allenheath-dt168/blob/main/PROTOCOL.md) | UDP 8700, status on 8702 / 224.0.0.231 | Preamp gain, pad, 48V | Read all, status messages |

- Two message families: dLive, Avantis and AHM (note-on mutes, NRPN levels, SysEx
  header `F0 00 00 1A 50 10`) and SQ and Qu-5/6/7 (NRPN parameter numbers). Parameter
  addresses differ between products.
- No delay or dynamics control was found in the dLive document, and no delay or EQ in
  the AHM document.
- The base MIDI channel is a setting on the desk. SQ also has a selectable fader taper.
- Level resolution differs: the Avantis document maps -54..+10 dB onto 7 bits (about
  0.5 dB per step); SQ linear taper uses 14 bits. Read-back must compare after rounding.
- No model or serial number query was found in the dLive and AHM documents.
- TLS ports require a user profile and password. The Avantis module states that MIDI
  connections ignore user profiles.
- AH-Net (port 51321, used by the Avantis and dLive/iLive modules) is proprietary and
  reverse engineered. The Avantis module warns that it may change or disappear.

## DSPs, wireless systems, monitors

| Device | Protocol |
| --- | --- |
| Q-SYS | [QRC: JSON-RPC, TCP port 1710](https://help.qsys.com/q-sys_9.10/Content/External_Control_APIs/QRC/QRC_Commands.htm) |
| Biamp Tesira | [Tesira Text Protocol](https://tesira-help.biamp.com/System_Control/Tesira_Text_Protocol/Overview.htm) |
| BSS Soundweb London | [Direct Inject protocol, TCP port 1023](https://help.harmanpro.com/Documents/135/Soundweb%20London%203rd%20Party%20Control.pdf) |
| Shure wireless | [Command strings, TCP port 2202](https://goknight.com/content/documentation/AD4_command-strings_en-US%20(1)%20(1).pdf) (reseller copy) |
| Sennheiser | [SSC / REST](https://docs.cloud.sennheiser.com/en-us/api-docs/api-docs_3rd_party_api_07_2026_en.pdf) |
| Neumann KH | SSC, [khtool](https://github.com/schwinn/khtool) |
| Genelec Smart IP | A Companion module exists. API not checked. |

## Related control projects

- [Bitfocus Companion](https://bitfocus.io/connections): about 900 device modules.
- [Mixing Station](https://mixingstation.app/ms-docs/use-cases/apis/): covers many
  consoles; the desktop version offers REST, WebSocket and OSC APIs.
- [DigiMixer](https://codeblog.jonskeet.uk/2024/01/02/digimixer-protocols/): protocol
  notes on several mixers.
- [Sisyfos](https://github.com/nrkno/sofie-sisyfos-audio-controller),
  [OpenMix](https://github.com/OpenMix-dev/OpenMix),
  [mixcore](https://github.com/mixproto/mixcore)
- AES70 libraries: [NanoOcp](https://github.com/ChristianAhrens/NanoOcp),
  [AES70py](https://aes70py.org/)

## Bitfocus Companion

Module source code is a second source for many entries above. See
[bitfocus-companion.md](bitfocus-companion.md) for how to use it and what it showed.

## Suggested next Adapters

1. **L-Acoustics**: widespread, HTTP, state can be read back. Obtain the vendor PDF.
2. **NEXO + Yamaha RCP**: one line codec for two device classes. Verify NEXO on hardware.
3. **Linea Research / Martin Audio Tipi** or **Meyer Galaxy**: public documentation.

Devices that already speak AES70 need no Adapter.

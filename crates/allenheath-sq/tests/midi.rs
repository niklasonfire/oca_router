use allenheath_sq::midi::{MidiChannel, MidiCodec, MidiMessage};
use native_io::Codec;

#[test]
fn running_status_and_split_frames_survive_interleaved_midi() {
    let mut codec = MidiCodec::new(MidiChannel::default());
    assert!(codec.decode(&[0xB0, 0x63]).is_empty());
    assert!(codec.decode(&[0x45, 0x62, 0x2c, 0xF8, 0x06]).is_empty());
    assert_eq!(
        codec.decode(&[0x4c, 0x26, 0x5b, 0x62, 0]),
        [MidiMessage::Set {
            address: 0x22ac,
            value: 0x265b
        }]
    );
    assert_eq!(
        codec.decode(&[
            0xB0, 0x63, 0, // target channel
            0xB1, 0x63, 0, 0x62, 1, 0x06, 0, 0x26, 1, // foreign NRPN
            0xF0, 0x63, 0, 0x62, 1, 0xF8, 0xF7, // SysEx
            0x90, 0x46, 0x7F, 0x45, 0x7F, // notes with running status
            0xC0, 3, 4, // program changes
            0xF2, 0, 1, // system common
            0xB0, 0x62, 0, 0x60, 0x7F,
        ]),
        [MidiMessage::Get { address: 0 }]
    );
    // System common cancels running status. A realtime byte does not.
    assert!(
        codec
            .decode(&[0xF1, 1, 0x63, 0, 0x62, 0, 0x60, 0x7F])
            .is_empty()
    );
}

#[test]
fn hex_commands_preserve_wire_bytes_and_replies_show_the_configured_channel() {
    let mut codec = MidiCodec::new(MidiChannel::new(16).unwrap());
    let command = codec.parse_native_command("bf6335 BF62 2B bf607F").unwrap();
    let bytes = codec.encode(&command).unwrap();
    assert_eq!(
        &*bytes,
        &[0xBF, 0x63, 0x35, 0xBF, 0x62, 0x2b, 0xBF, 0x60, 0x7F]
    );
    assert_eq!(codec.decode(&bytes), [MidiMessage::Get { address: 0x1aab }]);
    assert_eq!(
        codec.render_native_reply(MidiMessage::Set {
            address: 0x1aab,
            value: 0x096d
        }),
        "BF 63 35 BF 62 2B BF 06 12 BF 26 6D"
    );
    for malformed in ["  ", "b", "0xB0", "B0 GG", "Bé"] {
        assert!(
            codec.parse_native_command(malformed).is_err(),
            "{malformed}"
        );
    }
}

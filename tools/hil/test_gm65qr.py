"""gm65qr.sanitize_scan against the reply shapes on the wire — no bench.

The GM65's register replies leak into scan data when a trigger ACK races a
decode: seven bytes each, prefix 02 00 00 01, the register value, suffix
33 31 (gm65-scanner docs/GM65-PROTOCOL-FINDINGS.md "Response Format"; the
ACK is the same frame with the value 00, specter-diy's SUCCESS in
src/hosts/qr.py). sanitize_scan takes them off the head of a scan and
leaves everything else as it read it.

Run:
    cd tools/hil && python3 -m unittest discover -v
"""

import unittest

import gm65qr

CODE = b"https://amperstrand.no/tollgate?src=cyd&run=1"


def reply(value: int) -> bytes:
    """A register reply around `value`: the prefix, the value, the suffix."""
    return bytes([0x02, 0x00, 0x00, 0x01, value, 0x33, 0x31])


class SanitizeScan(unittest.TestCase):
    def test_leaked_get_reply_before_a_code_is_stripped(self):
        self.assertEqual(gm65qr.sanitize_scan(reply(0x87) + CODE), CODE)

    def test_leaked_ack_before_a_code_is_stripped(self):
        # What a set, a save or a baud write is answered with.
        self.assertEqual(gm65qr.sanitize_scan(reply(0x00) + CODE), CODE)

    def test_two_leaked_replies_before_a_code_are_stripped(self):
        self.assertEqual(gm65qr.sanitize_scan(reply(0x00) + reply(0x87) + CODE), CODE)

    def test_every_value_byte_makes_a_reply(self):
        # The value byte is the register's, any of the 256; a line feed too.
        for value in range(256):
            with self.subTest(value=value):
                self.assertEqual(gm65qr.sanitize_scan(reply(value) + CODE), CODE)

    def test_a_code_alone_is_unchanged(self):
        self.assertEqual(gm65qr.sanitize_scan(CODE), CODE)

    def test_a_frame_that_is_no_reply_is_kept(self):
        # Kept, as specter-diy keeps it (it strips SUCCESS alone) and as the
        # crate's strip_leaked_responses keeps it: the suffix is constant, so
        # bytes without it are not a reply the module sends, and scan data is
        # bare payload (findings doc "Scan Data Format"), so they may be the
        # code's own first bytes. Stripping them would spoil a good code.
        # A reply with its suffix gone (the virtual module's CorruptSuffix),
        # one with the suffix wrong, and the eight-byte find-baud echo
        # (`02 00 00 02 <lo> <hi> ..`, protocol.rs build_find_baud).
        for frame in (
            bytes([0x02, 0x00, 0x00, 0x01, 0x87, 0x00, 0x00]),
            bytes([0x02, 0x00, 0x00, 0x01, 0x00, 0x33, 0x30]),
            bytes([0x02, 0x00, 0x00, 0x02, 0x39, 0x01, 0x00, 0x00]),
        ):
            with self.subTest(frame=frame):
                self.assertEqual(gm65qr.sanitize_scan(frame + CODE), frame + CODE)

    def test_empty_input_stays_empty(self):
        self.assertEqual(gm65qr.sanitize_scan(b""), b"")


if __name__ == "__main__":
    unittest.main()

"""Regenerate audited Unity FSB setup arrays from the pinned vgmstream header."""
import argparse
import hashlib
import json
import re
from pathlib import Path

args = argparse.ArgumentParser()
args.add_argument("header", type=Path)
args.add_argument("--check", action="store_true")
options = args.parse_args()
root = Path(__file__).resolve().parents[1]
base = root / "crates/vnab-unity"
manifest = json.loads((base / "data/extra_setup_packets.json").read_text())
header = options.header.read_text()
target = base / "src/extra_setup_packets.rs"
current = target.read_text() if options.check else ""
lines = ["// Generated selected FSB Vorbis setup packets; not game audio.", "// Source: vgmstream 3a833c7bde6b2dab5f6051aa0863cb475e54acf7, vorbis_codebooks_fsb.h", "// License: ../data/LICENSE.vgmstream"]
for key, digest in manifest.items():
    match = re.search(r"static const uint8_t vcb_" + key + r"\[\] = \{(.*?)\};", header, re.S)
    if not match:
        raise ValueError("Missing setup " + key)
    data = bytes(int(x, 16) for x in re.findall(r"0x([0-9a-fA-F]{2})", match[1]))
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError("Checksum mismatch " + key)
    if options.check:
        array = re.search(r"static PACKET_" + key.upper() + r".*?= &\[(.*?)\];", current, re.S)
        if not array or data != bytes(int(x, 16) for x in re.findall(r"0x([0-9a-fA-F]{2})", array[1])):
            raise ValueError("Rust array mismatch " + key)
    lines += ["", "// SHA256 " + digest, "static PACKET_" + key.upper() + ": &[u8] = &["]
    for offset in range(0, len(data), 16):
        lines.append("    " + ", ".join(f"0x{x:02x}" for x in data[offset:offset+16]) + ",")
    lines.append("];")
lines += ["", "pub(crate) fn packet(id: u32) -> Option<&'static [u8]> {", "    Some(match id {"]
lines += [f"        0x{key} => PACKET_{key.upper()}," for key in manifest]
lines += ["        _ => return None,", "    })", "}"]
if not options.check:
    target.write_text("\n".join(lines) + "\n", encoding="utf8")
print(f"Verified {len(manifest)} setup packets")

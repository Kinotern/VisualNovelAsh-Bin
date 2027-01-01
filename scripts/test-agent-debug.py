"""Regression for the optional Windows off-screen browser. No desktop automation."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import tempfile


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path, nargs="?", default=Path("Release/tools/agent-debug/vnab-agent-debug.exe"))
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    root = Path(tempfile.mkdtemp(dir=Path("target").resolve(), prefix="agent-check-"))
    sample = root / "fixtures"
    sample.mkdir()
    (sample / "alpha.txt").write_text("distinctive file", encoding="utf8")
    (sample / "beta.txt").write_text("another file", encoding="utf8")
    actions = [
        dict(op="resize", width=1190, height=720),
        dict(op="open", path=str(sample)),
        dict(op="until", target={"id": "row:1:1"}, ms=5000),
        dict(op="click", target={"id": "row:1:1"}),
        dict(op="wait", ms=150),
        dict(op="state"),
        dict(op="shot"),
        dict(op="click", target={"text": "打开文件夹…"}),
        dict(op="state"),
        dict(op="choose", paths=[str(sample)]),
        dict(op="state"),
        dict(op="quit"),
    ]
    script = root / "input.jsonl"
    script.write_text("".join(json.dumps(a) + "\n" for a in actions), encoding="utf8")
    a, b = root / "a", root / "b"
    with subprocess.Popen([exe, a, script], creationflags=subprocess.CREATE_NO_WINDOW) as p:
        responses = subprocess.run(
            [exe, b], input=b'{"op":"bad"}\n{"op":"state"}\n{"op":"shot"}\n{"op":"quit"}\n',
            stdout=subprocess.PIPE, timeout=30, check=True, creationflags=subprocess.CREATE_NO_WINDOW
        )
        check(p.wait(timeout=30) == 0, f"script failed: {a}")
    first = [json.loads(line) for line in (a / "events.jsonl").read_text(encoding="utf8").splitlines()]
    second = [json.loads(line) for line in responses.stdout.splitlines()]
    check(first[0]["ready"] and second[0]["ready"], "missing ready event")
    check(not second[1]["ok"] and second[2]["ok"], "pipe failed to recover")
    check(first[6]["data"]["columns"][-1]["selected"] == "beta.txt", "click selected wrong row")
    check(first[9]["data"]["open_picker"]["folders"], "folder dialog missing")
    check(first[11]["data"]["open_picker"] is None, "picker did not close")
    check(not any(c["count"] for c in second[2]["data"]["columns"]), "roots shared")
    for folder, event, dimensions in [(a, first[7], (1190, 720)), (b, second[3], (1280, 800))]:
        data = (folder / event["data"]["png"]).read_bytes()
        check(data.startswith(b"\x89PNG\r\n\x1a\n") and struct.unpack(">II", data[16:24]) == dimensions, "wrong PNG")
    conflict = subprocess.run([exe, a, script], timeout=10, creationflags=subprocess.CREATE_NO_WINDOW)
    check(conflict.returncode != 0, "overwrote an existing session")
    print("PASS: script, pipe, concurrent isolation, clicks, virtual picker, PNG, no overwrite:", root)


if __name__ == "__main__":
    main()

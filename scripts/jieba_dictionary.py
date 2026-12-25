#!/usr/bin/env python3
"""Turn a local UTF-8 Jieba overlay into one version-pinned online ALTER."""
import argparse
import hashlib
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\U00020000-\U0002a6df"
                 r"\U0002a700-\U0002ebef\U0002f800-\U0002fa1f]{1,64}")


def canonical(lines):
    entries = {}
    for i, raw in enumerate(lines, 1):
        fields = raw.strip().split()
        if not fields or fields[0].startswith("#"):
            continue
        if len(fields) > 3 or not HAN.fullmatch(fields[0]) or not fields[0].isalnum():
            raise ValueError(f"line {i} must contain a Han word, optional frequency and optional tag")
        word = fields[0]
        if word in entries:
            raise ValueError(f"duplicate word at line {i}")
        freq = fields[1] if len(fields) >= 2 else "100000"
        if not re.fullmatch("[0-9]{1,7}", freq) or int(freq) > 1_000_000:
            raise ValueError(f"invalid frequency at line {i}")
        entries[word] = int(freq)
        if len(entries) > 256:
            raise ValueError("more than 256 words")
    words = " ".join(f"{w}:{entries[w]}" for w in sorted(entries))
    if not words or len(words.encode()) > 8192:
        raise ValueError("expected 1 to 8192 bytes after normalization")
    return words


def version(profile, words):
    base = hashlib.sha256((ROOT / "assets/jieba_dict.txt.gz").read_bytes()).hexdigest()
    digest = hashlib.sha256(b"wodenbase-jieba-v1\0" + base.encode() + profile.encode())
    if profile == "industrial":
        digest.update((ROOT / "src/storage/fulltext/industrial-v1.txt").read_bytes())
    digest.update(b"\0" + words.encode())
    return digest.hexdigest()


def identifier(value):
    if not value or len(value) > 64 or any(ord(c) < 32 for c in value):
        raise ValueError("invalid SQL identifier")
    return "`" + value.replace("`", "``") + "`"


def statement(table, index, profile, lines=None, restore=None):
    if profile not in ("default", "industrial"):
        raise ValueError("unknown dictionary profile")
    parts = table.split(".")
    if len(parts) > 2:
        raise ValueError("expected [database.]table")
    name = ".".join(map(identifier, parts))
    if restore is not None:
        if lines is not None or not re.fullmatch("[0-9a-fA-F]{64}", restore):
            raise ValueError("restore requires a single version digest")
        options = [f"dictionary_version='{restore.lower()}'"]
    else:
        words = canonical(lines) if lines is not None else ""
        options = [f"dictionary='{profile}'"]
        if words:
            options.append(f"user_dictionary='{words}'")
        options.append(f"dictionary_version='{version(profile, words)}'")
    return (f"ALTER TABLE {name} ALTER INDEX {identifier(index)} REBUILD WITH "
            f"({', '.join(options)}), ALGORITHM=INPLACE, LOCK=NONE;")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--table", required=True)
    parser.add_argument("--index", required=True)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--profile", choices=("default", "industrial"))
    group.add_argument("--restore")
    parser.add_argument("--file", type=Path)
    args = parser.parse_args()
    if not (args.restore or args.profile or args.file):
        parser.error("specify --file, --profile or --restore")
    if args.restore and args.file:
        parser.error("--restore cannot take a file")
    try:
        if args.file:
            with args.file.open(encoding="utf-8-sig") as file:
                print(statement(args.table, args.index, args.profile or "default", lines=file))
        else:
            print(statement(args.table, args.index, args.profile or "default", restore=args.restore))
    except (OSError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()

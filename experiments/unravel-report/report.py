#!/usr/bin/env python3
"""Read-only JSON adapter; the compiled Unravel engine owns report counting."""
import argparse
import fcntl
import hashlib
import json
import math
import os
import pathlib
import resource
import stat
import subprocess
import sys
import tempfile

MAX_BYTES = 32 * 1024 * 1024
MAX_ASSETS = 100_000
ENGINE_SHA256 = "489f08fa2b5126022ad4c12269d5712a885dc81013b107fb0bc10f8e42b75646"
MAX_ENGINE = 4 * 1024 * 1024
MAX_RESPONSE = 1024
STATUS = {**dict.fromkeys(('managed','protected','migrated','installed'), 0),
          **dict.fromkeys(('legacy','pending_review','unverified'), 1),
          **dict.fromkeys(('archived','deleted','recycled_observed','uninstalled'), 2)}
LEVEL = {'ai_report':0, 'path_observed':1, 'checksum_verified':2,
         'restore_tested':3, 'app_launch_verified':4}
SOURCE = {'dk':0, 'external':1, 'ai':2}
FIELDS = ('assets_total','review_required','dk_evidence','reported_evidence',
          'unknown_fields','inactive','launch_claims')

def unique_keys(pairs):
    result = {}
    for k, v in pairs:
        if k in result:
            raise ValueError('duplicate JSON key')
        result[k] = v
    return result

def reject_constant(_):
    raise ValueError('nonfinite JSON constant')

def finite_float(value):
    number = float(value)
    if not math.isfinite(number):
        raise ValueError('out-of-range JSON number')
    return number

class SingleUse(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest, None) is not None:
            parser.error(f'{option_string} must appear once')
        setattr(namespace, self.dest, values)

def read_regular(path, maximum):
    # Test type on the opened descriptor, not a racy path stat. O_NONBLOCK
    # keeps a named pipe from blocking before fstat; reject symbolic links.
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    with os.fdopen(fd, 'rb') as f:
        info = os.fstat(f.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > maximum:
            raise ValueError('not a bounded regular file')
        data = f.read(maximum + 1)
        if len(data) > maximum:
            raise ValueError('file exceeds limit')
        return data

def limit_engine_output():
    resource.setrlimit(resource.RLIMIT_FSIZE, (MAX_RESPONSE, MAX_RESPONSE))

def run_engine_result(path, data):
    if not path.is_absolute():
        raise ValueError('engine path must be absolute')
    engine = read_regular(path, MAX_ENGINE)
    if hashlib.sha256(engine).hexdigest() != ENGINE_SHA256:
        raise ValueError('unreviewed engine digest')
    # Execute precisely the bytes checked, not the user-supplied pathname.
    # This is Linux/WSL2 only; unsupported sealing fails closed.
    fd = os.memfd_create('deskkeeper-b1-engine', os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    try:
        with os.fdopen(os.dup(fd), 'wb') as pinned:
            pinned.write(engine)
        os.fchmod(fd, 0o500)
        # Linux UAPI fcntl.h constants: some Python builds omit these names.
        # Verify the kernel actually applied all four seals; never run unsealed.
        add_seals = getattr(fcntl, 'F_ADD_SEALS', 1033)
        get_seals = getattr(fcntl, 'F_GET_SEALS', 1034)
        seals = 0x000F  # SEAL | SHRINK | GROW | WRITE
        fcntl.fcntl(fd, add_seals, seals)
        if fcntl.fcntl(fd, get_seals) & seals != seals:
            raise ValueError('engine snapshot not sealed')
        os.lseek(fd, 0, os.SEEK_SET)
        # Anonymous temporary output has a kernel-enforced size bound; stderr
        # is discarded rather than accumulated. The child is short-lived.
        with tempfile.TemporaryFile() as output:
            result = subprocess.run([f'/proc/self/fd/{fd}'], input=data, stdout=output, stderr=subprocess.DEVNULL,
                                    timeout=10, check=False, pass_fds=(fd,), preexec_fn=limit_engine_output)
            output.seek(0)
            return result.returncode, output.read(MAX_RESPONSE + 1)
    finally:
        os.close(fd)

def run_pinned_engine(path, data):
    code, raw = run_engine_result(path, data)
    if code != 0:
        raise ValueError('engine rejected input')
    return raw

def parse_engine_output(raw, count):
    if len(raw) > MAX_RESPONSE:
        raise ValueError('engine response too large')
    parts = raw.decode('ascii').split()
    if len(parts) != 8 or parts[0] != 'DKR1' or any(not a.isascii() or not a.isdecimal() or len(a)>6 for a in parts[1:]):
        raise ValueError('invalid engine response')
    total, review, dk, reported, unknown, inactive, launch = values = list(map(int, parts[1:]))
    if (total != count or any(v > count for v in values) or review < total-dk or
        max(reported, unknown, launch) > review or dk+reported > total or dk+launch > total or
        inactive+review > total+(total-dk)):
        raise ValueError('engine report invariant failed')
    return dict(zip(FIELDS, values))

def encode(raw):
    doc = json.loads(raw, object_pairs_hook=unique_keys, parse_constant=reject_constant, parse_float=finite_float)
    if not isinstance(doc, dict):
        raise ValueError('expected DeskKeeper export object')
    if 'ok' in doc:
        if doc.get('ok') is not True or doc.get('command') != 'export' or type(doc.get('exit_code')) is not int or doc['exit_code'] != 0:
            raise ValueError('not a successful DeskKeeper export')
        doc = doc.get('data')
    if not isinstance(doc, dict) or doc.get('schema') != 'deskkeeper-export-v1' or type(doc.get('schema_version')) is not int or doc['schema_version'] != 1:
        raise ValueError('unsupported DeskKeeper export schema')
    assets = doc.get('assets')
    if not isinstance(assets, list) or len(assets) > MAX_ASSETS:
        raise ValueError('invalid asset count')
    output = bytearray(b'DKR1')
    ids = set()
    for entry in assets:
        if not isinstance(entry, dict) or not isinstance(entry.get('asset'), dict):
            raise ValueError('invalid asset entry')
        asset = entry['asset']
        fields = [asset.get(name) for name in ('id','status','evidence_level','evidence_source')]
        if any(not isinstance(v, str) or not v.strip() for v in fields):
            raise ValueError('missing or invalid asset reporting field')
        ident, status, level, source = fields
        if ident in ids:
            raise ValueError('duplicate asset ID')
        ids.add(ident)
        output.extend((STATUS.get(status,3), LEVEL.get(level,5), SOURCE.get(source,3)))
    return output, len(assets)

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--engine', required=True, action=SingleUse, type=pathlib.Path, help='absolute path to the exact pinned B1 Unravel engine')
    p.add_argument('export', type=pathlib.Path, help='existing DeskKeeper export JSON; opened read-only')
    args=p.parse_args()
    try:
        raw = read_regular(args.export, MAX_BYTES)
        data, count = encode(raw)
        counts = parse_engine_output(run_pinned_engine(args.engine, data), count)
        print(json.dumps({'schema':'deskkeeper-unravel-report-v1','source_sha256':hashlib.sha256(raw).hexdigest(),'counts':counts},sort_keys=True))
        return 0
    except (OSError, ValueError, TypeError, UnicodeError, AttributeError, subprocess.SubprocessError, RecursionError):
        # Avoid leaking user-provided asset paths or content in error messages.
        print('report refused: invalid input or engine failure',file=sys.stderr)
        return 2

if __name__=='__main__':
    raise SystemExit(main())

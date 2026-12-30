#!/usr/bin/env python3
"""Read-only JSON adapter; the compiled Unravel engine owns report counting."""
import argparse
import hashlib
import json
import pathlib
import subprocess
import sys

MAX_BYTES = 32 * 1024 * 1024
MAX_ASSETS = 100_000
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

def encode(raw):
    doc = json.loads(raw, object_pairs_hook=unique_keys)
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
    p.add_argument('--engine', required=True, type=pathlib.Path, help='absolute path to the trusted compiled Unravel engine')
    p.add_argument('export', type=pathlib.Path, help='existing DeskKeeper export JSON; opened read-only')
    args=p.parse_args()
    try:
        if not args.engine.is_absolute() or not args.engine.is_file():
            raise ValueError('engine must be an absolute path to an existing file')
        with args.export.open('rb') as f:
            raw=f.read(MAX_BYTES+1)
        if len(raw)>MAX_BYTES:
            raise ValueError('export exceeds 32 MiB experiment limit')
        data, count=encode(raw)
        r=subprocess.run([str(args.engine)], input=data, capture_output=True, timeout=10, check=True)
        parts=r.stdout.decode('ascii').split()
        if len(parts)!=8 or parts[0]!='DKR1' or any(not a.isdecimal() or len(a)>6 for a in parts[1:]):
            raise ValueError('invalid engine response')
        values=list(map(int,parts[1:]))
        if values[0]!=count or any(v>count for v in values):
            raise ValueError('engine report invariant failed')
        print(json.dumps({'schema':'deskkeeper-unravel-report-v1','source_sha256':hashlib.sha256(raw).hexdigest(),'counts':dict(zip(FIELDS,values))},sort_keys=True))
        return 0
    except (OSError, ValueError, TypeError, UnicodeError, subprocess.SubprocessError, RecursionError):
        # Avoid leaking user-provided asset paths or content in error messages.
        print('report refused: invalid input or engine failure',file=sys.stderr)
        return 2

if __name__=='__main__':
    raise SystemExit(main())

import hashlib, json, os, pathlib, subprocess, sys, tempfile, unittest
from report import run_engine_result

HERE = pathlib.Path(__file__).resolve().parent
ENGINE = pathlib.Path(os.environ['DK_REPORT_ENGINE']).resolve()
ADAPTER = HERE / 'report.py'

def row(i, status, level, source):
    return {'asset': {'id': f'asset-{i}', 'status': status, 'evidence_level': level, 'evidence_source': source, 'name': 'synthetic only', 'current_path': 'Z:\\synthetic'}, 'locations': []}

def export(rows):
    return {'schema': 'deskkeeper-export-v1', 'schema_version': 1, 'exported_at': '2000-01-01T00:00:00Z', 'assets': rows}

class ReportTests(unittest.TestCase):
    def invoke(self, payload):
        with tempfile.TemporaryDirectory() as tmp:
            f = pathlib.Path(tmp) / 'synthetic.json'
            f.write_text(json.dumps(payload), encoding='utf-8')
            h = hashlib.sha256(f.read_bytes()).hexdigest()
            out = subprocess.run([sys.executable, str(ADAPTER), '--engine', str(ENGINE), str(f)], capture_output=True, text=True, timeout=15)
            self.assertEqual(h, hashlib.sha256(f.read_bytes()).hexdigest())
            self.assertEqual([p.name for p in f.parent.iterdir()], ['synthetic.json'])
            return out
    def test_mixed(self):
        p = self.invoke(export([row(1,'managed','checksum_verified','dk'), row(2,'pending_review','ai_report','ai'), row(3,'archived','restore_tested','dk'), row(4,'installed','app_launch_verified','external'), row(5,'future_status','future_level','future_source')]))
        self.assertEqual(p.returncode, 0, p.stderr)
        a = json.loads(p.stdout)
        self.assertEqual(a['counts'], {'assets_total':5,'review_required':3,'dk_evidence':2,'reported_evidence':2,'unknown_fields':1,'inactive':1,'launch_claims':1})
        self.assertNotIn('Z:',p.stdout)
    def test_empty(self):
        p=self.invoke(export([])); self.assertEqual(p.returncode,0,p.stderr)
        self.assertEqual(sum(json.loads(p.stdout)['counts'].values()),0)
    def test_envelope(self):
        p=self.invoke({'ok':True,'command':'export','exit_code':0,'data':export([row(1,'managed','path_observed','dk')])}); self.assertEqual(p.returncode,0,p.stderr)
        self.assertEqual(json.loads(p.stdout)['counts']['dk_evidence'],1)
    def test_unsupported_schema(self):
        p=self.invoke({'schema':'wrong','schema_version':1,'assets':[]}); self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,'')
    def test_duplicate_ids(self):
        p=self.invoke(export([row(1,'managed','path_observed','dk'),row(1,'managed','path_observed','dk')])); self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,'')
    def test_untrusted_missing_field(self):
        q=row(1,'managed','path_observed','dk'); del q['asset']['evidence_source']; p=self.invoke(export([q])); self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,'')
    def test_failed_export(self):
        p=self.invoke({'ok':False,'command':'export','exit_code':12,'data':export([])}); self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,'')
    def test_exhaustive_categories(self):
        statuses = ['managed','legacy','protected','pending_review','migrated','archived','deleted','recycled_observed','installed','uninstalled','unverified','future_status']
        levels = ['ai_report','path_observed','checksum_verified','restore_tested','app_launch_verified','future_level']
        sources = ['dk','external','ai','future_source']
        rows=[]
        counts = dict.fromkeys(('assets_total','review_required','dk_evidence','reported_evidence','unknown_fields','inactive','launch_claims'),0)
        for status in statuses:
            for level in levels:
                for source in sources:
                    rows.append(row(len(rows),status,level,source))
                    counts['assets_total']+=1
                    confirmed_dk = source=='dk' and level in ('path_observed','checksum_verified','restore_tested')
                    counts['dk_evidence']+=confirmed_dk
                    counts['review_required']+=not confirmed_dk or status in ('legacy','pending_review','unverified','future_status')
                    counts['reported_evidence']+=source in ('external','ai') or level=='ai_report'
                    counts['unknown_fields']+=status=='future_status' or level=='future_level' or source=='future_source'
                    counts['inactive']+=status in ('archived','deleted','recycled_observed','uninstalled')
                    counts['launch_claims']+=level=='app_launch_verified'
        p=self.invoke(export(rows)); self.assertEqual(p.returncode,0,p.stderr)
        self.assertEqual(json.loads(p.stdout)['counts'],counts)
    def test_maximum_native_records(self):
        data=b'DKR1'+b'\x00\x02\x00'*100000
        code, raw = run_engine_result(ENGINE, data)
        self.assertEqual(code,0)
        self.assertEqual(raw,b'DKR1 100000 0 100000 0 0 0 0\n')
    def test_duplicate_json_key_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            f=pathlib.Path(tmp)/'duplicate.json'
            f.write_bytes(b'{"schema":"deskkeeper-export-v1","schema_version":1,"assets":[],"assets":[]}')
            p=subprocess.run([sys.executable,str(ADAPTER),'--engine',str(ENGINE),str(f)],capture_output=True,timeout=15)
            self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,b'')
    def test_untrusted_engine_never_executes(self):
        with tempfile.TemporaryDirectory() as t:
            d=pathlib.Path(t); f=d/'fixture.json'; f.write_text(json.dumps(export([])))
            marker=d/'executed'; fake=d/'fake-engine'
            fake.write_text('#!/bin/sh\nprintf x > "'+str(marker)+'"\nprintf "DKR1 0 0 0 0 0 0 0\\n"\n'); fake.chmod(0o700)
            p=subprocess.run([sys.executable,str(ADAPTER),'--engine',str(fake),str(f)],capture_output=True,timeout=5)
            self.assertNotEqual(p.returncode,0); self.assertFalse(marker.exists()); self.assertEqual(p.stdout,b'')
            with self.assertRaises(ValueError):run_engine_result(fake,b'DKR1')
            self.assertFalse(marker.exists())
    def test_duplicate_engine_option(self):
        with tempfile.TemporaryDirectory() as t:
            f=pathlib.Path(t)/'fixture.json'; f.write_text(json.dumps(export([])))
            p=subprocess.run([sys.executable,str(ADAPTER),'--engine',str(ENGINE),'--engine',str(ENGINE),str(f)],capture_output=True,timeout=5)
            self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,b'')
    def test_nonfinite_json_in_ignored_field(self):
        with tempfile.TemporaryDirectory() as t:
            f=pathlib.Path(t)/'fixture.json'
            for value in ('NaN','Infinity','-Infinity','1e999'):
                with self.subTest(value=value):
                    f.write_text('{"schema":"deskkeeper-export-v1","schema_version":1,"assets":[],"ignored":'+value+'}')
                    p=subprocess.run([sys.executable,str(ADAPTER),'--engine',str(ENGINE),str(f)],capture_output=True,timeout=5)
                    self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,b'')
    def test_fifo_refused_without_waiting(self):
        if not hasattr(os,'mkfifo'): self.skipTest('Linux only')
        with tempfile.TemporaryDirectory() as t:
            f=pathlib.Path(t)/'fifo'; os.mkfifo(f)
            p=subprocess.run([sys.executable,str(ADAPTER),'--engine',str(ENGINE),str(f)],capture_output=True,timeout=3)
            self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,b'')
    def test_symlink_export_refused(self):
        with tempfile.TemporaryDirectory() as t:
            d=pathlib.Path(t); target=d/'fixture.json'; target.write_text(json.dumps(export([])))
            link=d/'linked.json'; link.symlink_to(target)
            p=subprocess.run([sys.executable,str(ADAPTER),'--engine',str(ENGINE),str(link)],capture_output=True,timeout=5)
            self.assertNotEqual(p.returncode,0); self.assertEqual(p.stdout,b'')
    def test_actual_kernel_seals_prevent_writes(self):
        import fcntl
        fd=os.memfd_create('deskkeeper-test',os.MFD_ALLOW_SEALING)
        try:
            os.write(fd,b'fixture'); fcntl.fcntl(fd,getattr(fcntl,'F_ADD_SEALS',1033),0xF)
            self.assertEqual(fcntl.fcntl(fd,getattr(fcntl,'F_GET_SEALS',1034)) & 0xF, 0xF)
            with self.assertRaises(OSError):os.write(fd,b'x')
        finally: os.close(fd)
    def test_response_invariants(self):
        from report import parse_engine_output
        self.assertEqual(parse_engine_output(b'DKR1 1 0 1 0 0 0 0\n',1)['dk_evidence'],1)
        for response in [b'DKR1 1 0 1 0 1 0 0',b'DKR1 1 0 0 0 0 0 0',b'DKR1 1 1 1 1 0 0 0',b'DKR1 1 0 1 0 0 0 1',b'DKR1 1 1 1 0 0 0 1',b'DKR1 1 1 1 0 0 1 0']:
            with self.assertRaises(ValueError):parse_engine_output(response,1)
    def test_direct_engine_rejects_invalid_packets(self):
        for data in [b'',b'BAD!',b'DKR1\x00',b'DKR1\x05\x00\x00',b'DKR1'+b'\x00\x01\x00'*100001]:
            with self.subTest(length=len(data)):
                code, raw = run_engine_result(ENGINE, data)
                self.assertNotEqual(code,0); self.assertEqual(raw,b'')

if __name__=='__main__': unittest.main()

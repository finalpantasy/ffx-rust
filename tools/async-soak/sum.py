import json,sys
import os
# a bare TAG is looked up in $RUNS (default $WS/asyncfix-runs, as in run.sh)
RUNS=os.environ.get("RUNS") or os.path.join(os.environ.get("WS","A:/dev/ffx-rust-claude"),"asyncfix-runs")
D=sys.argv[1] if '/' in sys.argv[1] else os.path.join(RUNS,sys.argv[1])
r=json.load(open(D+"/result.json")) if os.path.exists(D+"/result.json") else {"soak":json.load(open(D+"/soak_partial.json")),"windows_out":{}}
print({k:r.get(k) for k in ('ok','error','exit','clean_quit','saves_unchanged','ini_unchanged_by_game','map_end')})
s=r['windows_out']['soak'] if 'soak' in r['windows_out'] else r['soak']
print('stalls',s['stalls'],'errors',s['errors'],'max_gap',s['max_gap_s'],'secs',s.get('secs'),'polls',s['polls'])
for c in s['cycles']:
    print(c['n'],c['t'],c['slot'],c.get('map_after'),(c.get('move_pacing') or '')[60:215],'|',c.get('autobattle','')[:100],'|',c.get('field_after','')[:50])
print('mem',s['mem'][::5],s['mem'][-1])
import re
import os
import os
fn=D+'/notes.txt'
n=open(fn,encoding='utf-8',errors='replace').read().split(chr(10)) if os.path.exists(fn) else []
print('notes bad:',[l[:200] for l in n if re.search(r'GPU error|panic|validation|device lost|worker',l,re.I) and 'runs on a render worker thread' not in l][:8])

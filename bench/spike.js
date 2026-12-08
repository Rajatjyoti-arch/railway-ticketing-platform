// The fixture generator supplies private, synthetic sessions for this run.
import http from 'k6/http';
import exec from 'k6/execution';
import {sleep} from 'k6';
import {SharedArray} from 'k6/data';
import {Counter, Trend} from 'k6/metrics';

const users = new SharedArray('accounts', () => JSON.parse(open(__ENV.FIXTURE)).users);
const {runs, pool, origin_date} = JSON.parse(open(__ENV.FIXTURE));
const endpoints = __ENV.BASE_URL.split(',');
const waits = new Trend('queue_wait_ms', true);
const holds = new Trend('hold_ms', true);
const confirmation = new Trend('arrival_to_confirmation_ms', true);
const mixed = __ENV.MIXED === '1';
const mixedRate = Number.parseInt(__ENV.RATE || '16', 10);
const mixedDuration = Number.parseInt(__ENV.DURATION || '90', 10);
const peers = Number.parseInt(__ENV.PEERS || '1', 10);
const cancelled = new Counter('cancelled');
const fallback = new Counter('replica_fallback');
const reads = new Counter('mixed_reads_ok');
const confirmed = new Counter('confirmed');
const checkouts = new Counter('checkout_accepted');
const soldOut = new Counter('inventory_unavailable');
const failures = new Counter('journey_failed');
const shed = new Counter('shed_requests');
const inventoryRetries = new Counter('inventory_busy_retries');
const arrival = (rate, duration, vus, startTime) => ({
  executor: 'constant-arrival-rate', rate, timeUnit: '1s', duration, startTime,
  preAllocatedVUs: vus, maxVUs: vus, gracefulStop: '60s',
});
export const options = {
  scenarios: mixed ? {mixed: arrival(mixedRate,`${mixedDuration}s`,Math.min(512,Math.max(32,mixedRate*8)), '0s')}
    : {warm: arrival(3,'5s',15,'0s'), spike: arrival(18,'12s',160,'5s')},
  summaryTrendStats: ['med','p(95)','p(99)','max'],
  systemTags: ['scenario','status','method','name','expected_response'],
  thresholds: {dropped_iterations:['count==0']},
};
export default function () {
  const index = exec.scenario.iterationInTest + (mixed || exec.scenario.name === 'warm' ? 0 : 20);
  const run = runs[index % runs.length];
  let replica = Math.floor(index / runs.length) % endpoints.length;
  const headers = {Authorization:'Bearer '+users[index], 'Content-Type':'application/json', 'Idempotency-Key':'spike-'+index};
  if (mixed && peers > 1) {
    // The runner explicitly trusts its local fixture address for this run.
    const peer = index % peers;
    headers['X-Real-IP'] = '198.18.' + Math.floor(peer / 256) + '.' + (peer % 256);
  }
  function call(method,path,name,body) {
    const request = () => http.request(method,endpoints[replica]+path,body===undefined ? null : JSON.stringify(body),{headers,tags:{name},timeout:'5s'});
    let response = request();
    if(mixed && response.status===0) {
      fallback.add(1);
      replica = 1-replica;
      response = request();
    }
    for(let retry=0;response.status===429;retry++){
      shed.add(1);
      if(!mixed || retry===2) break;
      sleep(0.1+Math.random()*0.25);
      response=request();
    }
    return response;
  }
  const finish = outcome => {
    if(outcome==='confirmed') confirmed.add(1);
    else if(outcome==='inventory_unavailable') soldOut.add(1);
    else {
      failures.add(1,{outcome});
      if(mixed) console.warn('Journey '+index+' failed with '+outcome);
    }
  };
  const start=Date.now();
  if(mixed){
    for(const [path,name] of [
      ['/v1/search?from=START&to=END&origin_date='+origin_date,'search'],
      ['/v1/runs/'+run+'/availability?from_stop=0&to_stop=3','availability'],
    ]){
      if(call('GET',path,name).status===200) reads.add(1,{name});
    }
  }
  const queue='/v1/runs/'+run+'/queue';
  const join=pool.quota ? queue+'?class='+pool.class+'&quota='+pool.quota : queue;
  let joined=false,grant;
  for(let poll=0;poll<50;poll++){
    const r=call(joined?'GET':'POST',joined?queue:join,joined?'queue_status':'queue_join');
    if(r.status===200){
      joined=true;
      const state=r.json();
      if(state.state==='ADMITTED'){grant=state.grant;break;}
      if(state.state!=='WAITING'){finish(state.state);return;}
    } else if(r.status!==429){finish('queue_error');return;}
    sleep(0.65+Math.random()*0.4);
  }
  if(!grant){finish('queue_timeout');return;}
  waits.add(Date.now()-start);
  headers['X-Admission-Grant']=grant;
  const payload={run_id:run,from_stop:0,to_stop:3,passengers:1,...pool};
  let hold=call('POST','/v1/holds','hold',payload);
  for (let retry=0; retry<3 && hold.status===409 && hold.json('code')==='inventory_busy'; retry++) {
    inventoryRetries.add(1);
    sleep(1 + Math.random() * 0.25);
    hold=call('POST','/v1/holds','hold',payload);
  }
  holds.add(hold.timings.duration);
  if(hold.status===409 && hold.json('code')==='inventory_unavailable'){finish('inventory_unavailable');return;}
  if(hold.status!==200){finish('hold_error');return;}
  const id=hold.json('id');
  const replay=call('POST','/v1/holds','hold_replay',payload);
  if(replay.status!==200||replay.json('id')!==id){finish('replay_error');return;}
  const booking='/v1/bookings/'+id;
  const checkout=call('POST',booking+'/checkout','checkout');
  if(checkout.status!==200){finish('checkout_error');return;}
  checkouts.add(1);
  // A replica can die holding a 15-second payment lease. Keep polling
  // through lease expiry so the client observes the resulting recovery tail.
  const confirmationDeadline=Date.now()+25000;
  for(let poll=0;mixed ? Date.now()<confirmationDeadline : poll<40;poll++){
    const result=call('GET',booking,'confirmation_status');
    if(result.status===200){
      const state=result.json('state');
      if(state==='CONFIRMED'){
        confirmation.add(Date.now()-start);
        if(mixed && index%10===0) {
          const cancellation = call('POST',booking+'/cancel','cancel');
          if(cancellation.status!==200 || cancellation.json('state')!=='CANCELLED'){
            finish('cancellation_error');
            return;
          }
          cancelled.add(1);
        }
        finish('confirmed');
        return;
      }
      if(state!=='HELD'){finish('booking_'+state);return;}
    } else if(result.status!==429){finish('confirmation_error');return;}
    sleep(0.25+Math.random()*0.15);
  }
  finish('confirmation_timeout');
}
export function handleSummary(data) {
  const metrics={};
  for(const [name,m] of Object.entries(data.metrics)) metrics[name]=m.values;
  return {[__ENV.SUMMARY]:JSON.stringify(metrics,null,2)};
}

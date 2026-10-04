@0xfd008afdc5dd2cde;

using Room = import "room.capnp";
using Coverage = import "host_coverage.capnp".Coverage;
using EventBody = import "host_events.capnp".EventBody;
using Timestamp = import "host_control.capnp".Timestamp;

struct HistoryQuery {
  selection @0 :HistorySelection;
  pageSize @1 :UInt64;
  union {
    first @2 :Void;
    cursor @3 :Text;
    checkpoint @4 :HistoryCheckpoint;
  }
}

struct HistorySelection {
  rooms @0 :List(UInt16);
  since @1 :Timestamp;
  until @2 :Timestamp;
  user @3 :Bool;
  namespace @4 :Text;
  coverageOnly @5 :Bool;
  filter @6 :EventFilter;
}

struct EventFilter {
  events @0 :List(Text);
  shards @1 :List(Text);
  userid @2 :Text;
}

struct HistoryCheckpoint {
  scope @0 :Text;
  cursor @1 :Text;
}

struct HistoryPage {
  reader @0 :HistoryReader;
  selection @1 :HistorySelection;
  observations @2 :List(JournalObservation);
  rejections @3 :List(RejectedEntry);
  visibleUnits @4 :List(Text);
  candidatesRead @5 :UInt64;
  checkpoint @6 :HistoryCheckpoint; # Its cursor is the page's next cursor.
  hasMore @7 :Bool;
  diagnostics @8 :Text;
  diagnosticsTruncated @9 :Bool;
}

struct HistoryReader {
  hostId @0 :Text;
  hostIdKind @1 :HostIdKind;
  effectiveUid @2 :UInt32;
  effectiveGid @3 :UInt32;
  groups @4 :List(UInt32);
  executable @5 :Text;
}

enum HostIdKind {
  machineId @0;
  bootId @1;
}

struct JournalPosition {
  unit @0 :Text;
  cursor @1 :Text;
  receiptTimestampUs @2 :UInt64;
}

struct RejectedEntry {
  position @0 :JournalPosition;
  reason @1 :Rejection;
}

enum Rejection {
  invalidEnvelope @0;
  invalidIdentity @1;
  invalidGameplay @2;
  invalidCoverage @3;
  unsupportedSchema @4;
}

struct JournalObservation {
  position @0 :JournalPosition;
  uid @1 :Text;
  cluster @2 :Text;
  shard @3 :Text;
  observedTimestampNs @4 :UInt64;
  resource @5 :List(Room.Value.Entry);
  attributes @6 :List(Room.Value.Entry);
  severityText @7 :Text;
  trace @8 :LogTrace;
  nonce @9 :Text;
  generation @10 :UInt64;
  union {
    gameplay @11 :Gameplay;
    coverage @12 :Coverage;
  }
}

struct LogTrace {
  traceId @0 :Text;
  spanId @1 :Text;
  traceFlags @2 :UInt8;
}

struct Gameplay {
  body @0 :EventBody;
  sessionId @1 :Text;
  seq @2 :UInt64;
  tick @3 :UInt64;
  monotonicMs @4 :UInt64;
  cycle @5 :Room.UInt64Value;
}

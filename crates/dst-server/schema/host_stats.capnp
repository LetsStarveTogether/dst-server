@0xd752057f71aa2d70;

using Room = import "room.capnp";

struct TelemetryStats {
  streams @0 :StreamLoss;
  rpc @1 :List(RpcStream);
  localOutput @2 :LocalOutputStats;
  processes @3 :List(Process);
  receivers @4 :List(Receiver);
  exporter @5 :ExportStats;
}

struct StreamLoss {
  sourceGaps @0 :UInt64;
  relayDropped @1 :UInt64;
  observationFailed @2 :UInt64;
}

struct RpcStream {
  kind @0 :Room.StreamKind;
  accepted @1 :UInt64;
  invalid @2 :UInt64;
  tooLarge @3 :UInt64;
  byteFull @4 :UInt64;
  pendingRecords @5 :UInt64;
  pendingBytes @6 :UInt64;
  closed @7 :Bool;
}

struct LocalOutputStats {
  queuedRecords @0 :UInt64;
  pendingRecords @1 :UInt64;
  pendingBytes @2 :UInt64;
  closed @3 :Bool;
  accepted @4 :UInt64;
  written @5 :UInt64;
  dropped @6 :UInt64;
  queueFull @7 :UInt64;
  byteFull @8 :UInt64;
  closedDropped @9 :UInt64;
  writeFailed @10 :UInt64;
}

struct Process {
  shard @0 :Text;
  dropped @1 :Counters;
  oversized @2 :Counters;
  readErrors @3 :Counters;
}

struct Counters {
  reply @0 :UInt64;
  lifecycle @1 :UInt64;
  stdout @2 :UInt64;
  stderr @3 :UInt64;
}

struct Receiver {
  shard @0 :Text;
  rejections @1 :List(RejectionCount);
  lastRejection @2 :TelemetryRejection;
}

struct RejectionCount {
  reason @0 :RejectionReason;
  count @1 :UInt64;
}

struct TelemetryRejection {
  source @0 :ProcessStream;
  bytes @1 :Room.UInt64Value;
  reason @2 :RejectionReason;
  position @3 :JsonPosition;
}

struct JsonPosition {
  line @0 :UInt64;
  column @1 :UInt64;
}

enum ProcessStream {
  reply @0;
  lifecycle @1;
  stdout @2;
  stderr @3;
}

enum RejectionReason {
  length @0;
  jsonEof @1;
  jsonSyntax @2;
  jsonData @3;
  jsonIo @4;
  complexity @5;
  schema @6;
  nonce @7;
  generation @8;
  sequence @9;
}

struct ExportStats {
  accepted @0 :UInt64;
  exported @1 :UInt64;
  rejected @2 :UInt64;
  failed @3 :UInt64;
  timedOut @4 :UInt64;
  shutdownDropped @5 :UInt64;
  invalid @6 :UInt64;
  tooLarge @7 :UInt64;
  queueFull @8 :UInt64;
  queueBytesFull @9 :UInt64;
  closedDropped @10 :UInt64;
  retries @11 :UInt64;
  pendingRecords @12 :UInt64;
  pendingBytes @13 :UInt64;
  closed @14 :Bool;
  hasLastError @15 :Bool; # Collector diagnostics stay on the host.
}

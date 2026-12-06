@0xc9715dc95c0f9b6e;

using Room = import "room.capnp";

struct ControlStatus {
  policy @0 :Room.Policy;
  schedule @1 :ScheduleState;
  maintenance @2 :ModMaintenance;
  recovery @3 :RecoveryState;
}

struct Timestamp {
  unixSeconds @0 :Int64;
  nanoseconds @1 :UInt32;
}

struct ScheduleState {
  open @0 :Bool;
  openingId @1 :Timestamp;
  nextChange @2 :Timestamp;
}

struct UpdateTarget {
  id @0 :UInt64;
  version @1 :Text;
  shards @2 :List(Text);
}

struct ModOrigin {
  operationId @0 :Text;
  source @1 :Source;
  enum Source {
    rpc @0;
    manual @1;
    modAuto @2;
  }
}

struct ModMaintenance {
  attempts @0 :UInt8;
  manual @1 :Bool;
  resumeGame @2 :Bool = true;
  targets @3 :List(UpdateTarget);
  hasError @4 :Bool;
  origin @5 :ModOrigin;
  union {
    idle @6 :Void;
    pending @7 :Void;
    announcing :group {
      deadline @8 :Timestamp;
      nextNotice @9 :Timestamp;
    }
    stopping @10 :Void;
    updating @11 :Void;
    verifying @12 :Void;
    retryNotBefore @13 :Timestamp;
    failed @14 :Void;
  }
}

struct RecoveryState {
  union {
    clear @0 :Void;
    observed @1 :List(RecordedLoad);
    confirmed :group {
      files @2 :List(RecordedLoad);
      rollbackBefore @3 :UInt64;
    }
    pinned :group {
      snapshotId @4 :UInt64;
      shards @5 :List(ShardPlan);
    }
    used @6 :List(Text);
  }
}

struct RecordedLoad {
  shard @0 :Text;
  sessionId @1 :Text;
  worldFile @2 :Text;
  sha256 @3 :Text;
}

struct SavedShard {
  sessionId @0 :Text;
  snapshotId @1 :UInt64;
  worldFile @2 :Text;
}

struct ShardPlan {
  shard @0 :Text;
  original @1 :SavedShard;
  target @2 :SavedShard;
  before @3 :Text;
  after @4 :Text;
}

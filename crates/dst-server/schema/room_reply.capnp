@0x9636079f5a158bea;

using Room = import "room.capnp";
using Status = import "host_status.capnp";
using Counters = import "host_stats.capnp".Counters;
using GameReply = import "game_reply.capnp".GameReply;

# The local Agent can return editable secrets and full diagnostics.
struct Reply {
  union {
    invalid @0 :Void;
    game @1 :Status.LocalGameStatus;
    shard @2 :Status.LocalShardStatus;
    stopped @3 :StopResult;
    restarted @4 :Restarted;
    queued @5 :Queued;
    configuration @6 :Configuration;
    configured @7 :Configured;
    policy @8 :Room.Policy;
    saved @9 :SaveReceipt;
    native @10 :Room.Value;
    player @11 :PlayerLocation;
    permissions @12 :Permissions;
    users @13 :List(Text);
    text @14 :Text;
    count @15 :UInt64;
    shared @16 :GameReply;
  }
}

struct StopResult {
  forceRequested @0 :Bool;
  shards @1 :List(ShardExit);
}

struct ShardExit {
  shard @0 :Text;
  union {
    exit @1 :ExitSummary;
    error @2 :Room.Error;
  }
}

struct ExitSummary {
  returncode @0 :Status.Int32Value;
  forced @1 :Bool;
  outputDrained @2 :Bool;
  protocolError @3 :Text;
  dropped @4 :Counters;
  oversized @5 :Counters;
  readErrors @6 :Counters;
}

struct Restarted {
  stopped @0 :StopResult;
  restart @1 :Bool;
}

struct Queued {
  restart @0 :Bool;
}

struct Configuration {
  cluster @0 :Room.Value;
  policy @1 :Room.Policy;
  template @2 :Text;
}

struct Configured {
  changed @0 :List(Text);
  policyChanged @1 :Bool;
}

struct SaveReceipt {
  snapshotId @0 :UInt64;
  sessionsByShard @1 :List(Session);

  struct Session {
    shard @0 :Text;
    sessionId @1 :Text;
  }
}

enum PlayerState {
  loading @0;
  active @1;
  departing @2;
  disconnected @3;
  conflict @4;
}

struct PlayerLocation {
  userid @0 :Text;
  shard @1 :Text;
  identity @2 :Status.SessionIdentity;
  state @3 :PlayerState;
  player @4 :Room.Value;
}

struct Permissions {
  adminlist @0 :List(Text);
  whitelist @1 :List(Text);
  blocklist @2 :List(Text);
}

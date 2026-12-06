@0xd16ce0e229f37a1b;

using Room = import "room.capnp";
using Control = import "host_control.capnp";
using Failure = import "host_error.capnp".Failure;

# Only HostStatus may cross the Host connection.
struct HostStatus {
  number @0 :UInt16 = 65535;
  service @1 :UnitStatus;
  saved @2 :Control.ControlStatus;
  game @3 :GameStatus;
  hasConfigurationError @4 :Bool;
  hasError @5 :Bool;
}

struct Int32Value { value @0 :Int32; }
struct UInt32Value { value @0 :UInt32; }

struct UnitStatus {
  name @0 :Text;
  load @1 :Text;
  active @2 :Text;
  sub @3 :Text;
  jobId @4 :UInt32;
  result @5 :Text;
  execMainCode @6 :Int32Value;
  execMainStatus @7 :Int32Value;
  restart @8 :Text;
  restartUsec @9 :Text;
  startLimitIntervalUsec @10 :Text;
  startLimitBurst @11 :UInt32Value;
  restartPreventExitStatus @12 :Text;
}

struct GameStatus {
  room @0 :RoomStatus;
  agent @1 :AgentStatus;
}

# The Unix socket carries the public projection and the matching diagnostics.
struct LocalGameStatus {
  status @0 :GameStatus;
  roomError @1 :Room.Error;
  shardErrors @2 :List(ShardError); # Failed shards in room order.
  agentError @3 :Text;
  modCheckError @4 :Text;
  maintenanceError @5 :Text;
  exporterError @6 :Text;
  unavailable @7 :List(ModCheck.Unavailable);
  statisticsError @8 :Text;

  struct ShardError {
    name @0 :Text;
    error @1 :Room.Error;
  }
}

struct LocalShardStatus {
  status @0 :ShardStatus;
  error @1 :Room.Error;
}

struct AgentStatus {
  control @0 :Control.ControlStatus;
  ready @1 :Bool;
  requiresContainerRestart @2 :Bool;
  hasError @3 :Bool;
  modCheck @4 :ModCheck;
  telemetry @5 :Room.Value; # TelemetryStats with local diagnostics withheld.
}

struct ModCheck {
  checkedAt @0 :Control.Timestamp;
  targets @1 :List(Control.UpdateTarget);
  versions @2 :List(Versions);
  unavailable @3 :List(Unavailable);
  hasError @4 :Bool;

  struct Versions {
    id @0 :UInt64;
    loaded @1 :List(Loaded);
    declared @2 :Text;
  }
  struct Loaded {
    shard @0 :Text;
    version @1 :Text;
  }
  struct Unavailable {
    id @0 :UInt64;
    reason @1 :Text;
  }
}

enum Phase {
  stopped @0;
  preparing @1;
  starting @2;
  running @3;
  stopping @4;
  failed @5;
}

struct RoomStatus {
  phase @0 :Phase;
  master @1 :Text;
  shards @2 :List(ShardStatus);
  operations @3 :OperationHistory;
  error @4 :Failure;
}

struct ShardStatus {
  name @0 :Text;
  isMaster @1 :Bool;
  phase @2 :Phase;
  pid @3 :UInt32Value;
  identity @4 :SessionIdentity;
  readiness @5 :Readiness;
  error @6 :Failure;
}

struct SessionIdentity {
  sessionId @0 :Text;
  processId @1 :Text;
  generation @2 :UInt64;
}

struct Readiness {
  processRunning @0 :Bool;
  worldLoaded @1 :Bool;
  controlReady @2 :Bool;
  missingShards @3 :List(Text);
}

struct OperationHistory {
  current @0 :OperationStatus;
  last @1 :OperationStatus;
}

struct OperationStatus {
  id @0 :Text;
  method @1 :Text;
  target @2 :Room.Target;
  startedAtNs @3 :UInt64;
  completedAtNs @4 :Room.UInt64Value;
  error @5 :ErrorCode;

  struct ErrorCode { code @0 :Room.ErrorCode; }
}

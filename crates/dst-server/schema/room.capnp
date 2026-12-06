@0x92b0cf161f9dcbde;

using Reply = import "room_reply.capnp";

const defaultGentlemanMessage :Text = "同志们，{remaining} 秒后关服维护啦 (｡･ω･)ﾉ";

# Dynamic game and MOD data stays structured on the wire.
struct Value {
  union {
    null @0 :Void;
    boolean @1 :Bool;
    signed @2 :Int64;
    unsigned @3 :UInt64;
    float @4 :Float64;
    text @5 :Text;
    list @6 :List(Value);
    object @7 :List(Entry);
    decimal @8 :Text; # Exact numbers outside the native integer/float representations.
  }
  struct Entry {
    key @0 :Text;
    value @1 :Value;
  }
}

struct Target {
  union {
    room @0 :Void;
    shard @1 :Text;
  }
}

# Absent pointers represent None; zero, false and empty text remain distinct.
struct BoolValue { value @0 :Bool; }
struct UInt32Value { value @0 :UInt32; }
struct UInt64Value { value @0 :UInt64; }
struct Float64Value { value @0 :Float64; }

struct Countdown {
  template @0 :Text;
  delay @1 :Float64 = 60;
  interval @2 :Float64 = 30;
  parameters @3 :List(Parameter);

  struct Parameter {
    name @0 :Text;
    union {
      text @1 :Text;
      decimal @2 :Text; # Exact finite number as displayed in the notice.
    }
  }
}

struct DailyWindow {
  startMinute @0 :UInt16;
  endMinute @1 :UInt16;
}

struct Policy {
  timezone @0 :Text;
  schedule @1 :List(DailyWindow);
  modAutoUpdate @2 :Bool = true;
  idleRegeneration @3 :Bool;
}

struct Envelope {
  target @0 :Target;
  request @1 :Request;
  timeout @2 :Float64Value;
}

struct Request {
  union {
    status @0 :Void;
    start @1 :Void;
    stop @2 :NoticeArguments;
    restart @3 :NoticeArguments;
    kill @4 :Void;
    updateMods @5 :UpdateModsArguments;
    readConfiguration @6 :Void;
    configure @7 :ConfigureArguments;
    setPolicy @8 :SetPolicyArguments;
    execute @9 :SourceArguments;
    executeJson @10 :SourceArguments;
    evaluate @11 :SourceArguments;
    executeAll @12 :SourceArguments;
    announce @13 :AnnounceArguments;
    save @14 :Void;
    pause @15 :PauseArguments;
    reset @16 :Void;
    rollback @17 :RollbackArguments;
    regenerate @18 :RegenerateArguments;
    regenerateShard @19 :RegenerateShardArguments;
    snapshots @20 :SnapshotsArguments;
    rollbackToDay @21 :RollbackToDayArguments;
    rollbackToSnapshot @22 :RollbackToSnapshotArguments;
    health @23 :Void;
    presence @24 :Void;
    room @25 :Void;
    world @26 :Void;
    runtime @27 :Void;
    mods @28 :Void;
    connectedShards @29 :Void;
    listPlayers @30 :Void;
    getPlayer @31 :PlayerArguments;
    inventory @32 :PlayerArguments;
    kick @33 :PlayerArguments;
    ban @34 :BanArguments;
    blocklist @35 :Void;
    isBlocked @36 :PlayerArguments;
    unban @37 :PlayerArguments;
    isAdmin @38 :PlayerArguments;
    readPermissions @39 :Void;
    setAdmin @40 :SetAdminArguments;
    setVitals @41 :SetVitalsArguments;
    killPlayer @42 :PlayerArguments;
    revive @43 :PlayerArguments;
    despawn @44 :PlayerArguments;
    migrate @45 :MigrateArguments;
    teleport @46 :TeleportArguments;
    give @47 :ItemArguments;
    remove @48 :ItemArguments;
    isWhitelisted @49 :PlayerArguments;
    whitelist @50 :PlayerArguments;
    unwhitelist @51 :PlayerArguments;
    voteCommands @52 :Void;
    getVote @53 :Void;
    startVote @54 :StartVoteArguments;
    cancelVote @55 :Void;
    editConfiguration @56 :EditConfigurationArguments;
    saveMapSnapshot @57 :Void;
    gentlemanShutdown @58 :GentlemanShutdownArguments;
  }

  struct NoticeArguments {
    notice @0 :Countdown;
  }
  struct GentlemanShutdownArguments {
    message @0 :Text = .defaultGentlemanMessage;
    interval @1 :Float64 = 10;
    delay @2 :Float64 = 120;
  }
  struct UpdateModsArguments {
    restart @0 :Bool;
    notice @1 :Countdown;
  }
  struct ConfigureArguments {
    configuration @0 :Value;
    replacePermissions @1 :Bool;
  }
  struct SetPolicyArguments {
    policy @0 :Policy;
  }
  struct EditConfigurationArguments {
    # Apply changes in order, including repeated pointers, then unset fields.
    changes @0 :List(Change);
    unset @1 :List(Text);

    struct Change {
      pointer @0 :Text;
      value @1 :Value; # Required even for an explicit null.
    }
  }
  struct SourceArguments {
    source @0 :Text;
  }
  struct AnnounceArguments {
    message @0 :Text;
    count @1 :UInt64 = 1;
    interval @2 :Float64 = 30;
  }
  struct PauseArguments {
    paused @0 :Bool;
  }
  struct RollbackArguments {
    count @0 :UInt64 = 1;
  }
  struct RegenerateArguments {
    expectedSessionId @0 :Text;
    requireEmpty @1 :BoolValue;
    seeds @2 :List(ShardSeed);
    struct ShardSeed {
      shard @0 :Text;
      seed @1 :UInt32;
    }
  }
  struct RegenerateShardArguments {
    preserveSettings @0 :Bool = true;
    seed @1 :UInt32Value;
  }
  struct SnapshotsArguments {
    limit @0 :UInt64 = 100;
    before @1 :UInt64Value;
  }
  struct RollbackToDayArguments {
    day @0 :UInt64;
  }
  struct RollbackToSnapshotArguments {
    sessionId @0 :Text;
    snapshotId @1 :UInt64;
  }
  struct PlayerArguments {
    userid @0 :Text;
  }
  struct BanArguments {
    userid @0 :Text;
    seconds @1 :UInt64Value;
  }
  struct SetAdminArguments {
    userid @0 :Text;
    enabled @1 :Bool;
  }
  struct StartVoteArguments {
    command @0 :Text;
    starterUserid @1 :Text;
    targetUserid @2 :Text;
  }
  struct SetVitalsArguments {
    userid @0 :Text;
    health @1 :Float64Value;
    hunger @2 :Float64Value;
    sanity @3 :Float64Value;
    temperature @4 :Float64Value;
    moisture @5 :Float64Value;
  }
  struct MigrateArguments {
    userid @0 :Text;
    shardId @1 :Text;
    portalId @2 :UInt64 = 1;
  }
  struct TeleportArguments {
    userid @0 :Text;
    x @1 :Float64;
    y @2 :Float64;
    z @3 :Float64;
  }
  struct ItemArguments {
    userid @0 :Text;
    item @1 :Text;
    count @2 :UInt64 = 1;
  }
}

enum ErrorCode {
  invalid @0;
  notReady @1;
  busy @2;
  unsupported @3;
  notFound @4;
  conflict @5;
  partialFailure @6;
  unknown @7;
  transport @8;
  timeout @9;
  overflow @10;
  staleReference @11;
  lua @12;
  protocol @13;
  internal @14;
}

struct Error {
  code @0 :ErrorCode;
  message @1 :Text;
  context @2 :ErrorContext;
}

struct PublicError {
  number @0 :UInt64Value;
  action @1 :Text;
  stage @2 :Text;
  submitted @3 :BoolValue;
  applied @4 :BoolValue;
  field @5 :Text;
  operationId @6 :Text;
  operationSucceeded @7 :BoolValue;
}

# Only the local Agent carries diagnostics and nested causes.
struct ErrorContext {
  union {
    invalid @0 :Void;
    empty @1 :Void;
    diagnostic @2 :Value;
    public @3 :PublicError;
    shutdown @4 :Void;
    driver @5 :DriverError;
    check @6 :Check;
    health @7 :List(ShardError);
    unconfirmed @8 :Unconfirmed;
    stopped @9 :Reply.StopResult;
    stopShard @10 :StopShard;
    cleanup @11 :Cleanup;
  }

  struct Check {
    command @0 :Text;
    shards @1 :List(Text);
    cause @2 :ErrorContext;
  }

  struct ShardError {
    shard @0 :Text;
    error @1 :Error;
  }

  struct Unconfirmed {
    command @0 :Text;
    shard @1 :Text;
    cause @2 :Error;
    dispatch @3 :Error;
  }

  struct StopShard {
    stopped @0 :Reply.ExitSummary;
    forceRequested @1 :Bool;
    cause @2 :ErrorContext;
  }

  struct Cleanup {
    cause @0 :ErrorContext;
    union {
      stopped @1 :Reply.StopResult;
      error @2 :Error;
    }
  }
}

struct DriverError {
  code @0 :Code;
  message @1 :Text;
  requestId @2 :Text;
  written @3 :Bool;
  accepted @4 :Bool;
  reason @5 :Reason;

  enum Code {
    invalidRequest @0;
    notReady @1;
    busy @2;
    unsupported @3;
    notFound @4;
    staleReference @5;
    lua @6;
    unknown @7;
    timeout @8;
    transport @9;
    protocol @10;
  }

  struct Reason {
    value @0 :ControlFailureReason;
  }

  enum ControlFailureReason {
    json @0;
    identity @1;
    generation @2;
    bootstrap @3;
    rpc @4;
    control @5;
    lifecycle @6;
    length @7;
    transport @8;
    invalidFrame @9;
  }
}

struct Batch {
  records @0 :List(Value);
  dropped @1 :UInt64;
  closed @2 :Bool;
}

enum StreamKind {
  logs @0;
  lifecycle @1;
  events @2;
}

interface Subscription {
  next @0 (maxItems :UInt16) -> (batch :Batch);
  close @1 ();
}

@0xf60e6306e00c1a93;

using Room = import "room.capnp";
using GameReply = import "game_reply.capnp".GameReply;
using Failure = import "host_error.capnp".Failure;
using Status = import "host_status.capnp".HostStatus;
using History = import "host_history.capnp";
using RoomInfo = import "host_info.capnp".RoomInfo;

# Verify the node and protocol version before submitting a command.
interface Host @0x87768f8e9ace0a55 {
  hello @0 () -> (node :Text, version :UInt16);
  execute @1 (request :Command) -> (response :Reply, archive :Archive);
}

# The capability is only returned with a successful download descriptor.
interface Archive {
  # Read sequentially until Download.length bytes, 256 KiB per call except the last.
  next @0 () -> (chunk :Data);
}

struct Command {
  union {
    invalid @0 :Void;
    list @1 :Void;
    operate @2 :Operate;
    deploy @3 :UInt16 = 65535;
    history @4 :History.HistoryQuery;
    export @5 :Export;
    stats @6 :Data;
    activity @7 :Activity;
    backupActivity @8 :UInt16 = 65535;
  }
}

struct Activity {
  number @0 :UInt16 = 65535;
  options @1 :Data;
}

struct Operate {
  number @0 :UInt16 = 65535;
  union {
    invalid @1 :Void;
    status @2 :Bool = true;
    publicInfo @3 :Advertise;
    start @4 :Lifecycle;
    stop @5 :Lifecycle;
    restart @6 :Lifecycle;
    waitReady @7 :Float64 = 900;
    updateMods @8 :Room.Request.UpdateModsArguments;
    setPolicy @9 :Room.Policy;
    call @10 :Room.Request;
    gentlemanShutdown @11 :Room.Request.GentlemanShutdownArguments;
  }
}
struct Advertise { address @0 :Text; }
struct Lifecycle {
  wait @0 :Bool = true;
  timeout @1 :Float64 = 900;
}
struct Export {
  number @0 :UInt16 = 65535;
  stopped @1 :Bool;
  clientCompatible @2 :Bool;
  compressionLevel @3 :UInt32 = 9;
}

struct Reply {
  union {
    invalid @0 :Void;
    error @1 :Failure;
    list @2 :List(RoomResult);
    operation @3 :OperationResult;
    deployed @4 :RoomInfo;
    history @5 :History.HistoryPage;
    download @6 :Download;
    stats @7 :Data;
    activity @8 :Data;
  }
}

struct RoomResult {
  number @0 :UInt16 = 65535;
  union {
    status @1 :Status;
    error @2 :Failure;
  }
}

struct OperationResult {
  union {
    invalid @0 :Void;
    status @1 :Status;
    publicInfo @2 :RoomInfo;
    submitted @3 :Submission;
    mods @4 :ModUpdate;
    done @5 :Void;
    call @6 :GameReply;
  }
}
struct Submission {
  number @0 :UInt16 = 65535;
  action @1 :Action;
}
enum Action {
  start @0;
  stop @1;
  restart @2;
}
struct ModUpdate {
  restarted @0 :Bool;
  verificationPending @1 :Bool;
}
struct Download {
  filename @0 :Text;
  length @1 :UInt64;
}

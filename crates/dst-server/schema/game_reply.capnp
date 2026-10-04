@0xd6848095ccfbab80;

using Value = import "room.capnp".Value;

# Only the results of public game calls may cross the Host connection.
struct GameReply {
  union {
    invalid @0 :Void;
    boolean @1 :Bool;
    done @2 :Void;
    snapshot @3 :SnapshotRecord;
    snapshots @4 :SnapshotList;
    shards @5 :List(ShardSuccess);
  }
}

struct SnapshotRecord {
  snapshotId @0 :UInt64 = 18446744073709551615; # Zero is a valid catalog ID.
  worldFile @1 :Text;
  metadata @2 :Value;
}

struct SnapshotList {
  sessionId @0 :Text;
  snapshots @1 :List(SnapshotRecord);
  hasMore @2 :Bool;
}

# A failed shard makes the entire call a partial failure.
struct ShardSuccess {
  shard @0 :Text;
  value @1 :Value;
}

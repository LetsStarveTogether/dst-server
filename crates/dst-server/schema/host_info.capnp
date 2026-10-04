@0x83a5123481a55bde;

using Room = import "room.capnp";

struct RoomInfo {
  number @0 :UInt16 = 65535;
  name @1 :Text;
  template @2 :Text;
  gameMode @3 :Text;
  maxPlayers @4 :UInt64;
  pvp @5 :Bool;
  pauseWhenEmpty @6 :Bool;
  passwordRequired @7 :Bool;
  timezone @8 :Text;
  schedule @9 :List(Room.DailyWindow);
  idleRegeneration @10 :Bool;
  workshopIds @11 :List(UInt64);
  shards @12 :List(ShardInfo);
}

struct ShardInfo {
  directory @0 :Text; # Unique key independent of the optional display name.
  name @1 :Text;
  isMaster @2 :Bool;
  worldKind @3 :Text;
  settingsPreset @4 :Text;
  worldgenPreset @5 :Text;
  union {
    unpublished @6 :Void;
    gamePort @7 :UInt16;
  }
  connectCode @8 :Text;
}

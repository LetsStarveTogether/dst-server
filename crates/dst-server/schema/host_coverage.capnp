@0x99872fe990b7ceb6;

enum TelemetryProfile {
  off @0;
  timeline @1;
  play @2;
}

enum TelemetryStatus {
  disabled @0;
  active @1;
  degraded @2;
  failed @3;
}

enum Capability {
  disabled @0;
  active @1;
  unsupported @2;
  failed @3;
}

enum Fault {
  callbackFailed @0;
  encodingFailed @1;
  eventTooLarge @2;
  installationFailed @3;
  queueFull @4;
  scheduleFailed @5;
  writeFailed @6;
}

struct Coverage {
  agentInstanceId @0 :Text;
  requestedProfile @1 :TelemetryProfile;
  profile @2 :TelemetryProfile;
  telemetryStatus @3 :TelemetryStatus;
  capabilities @4 :List(CapabilityEntry);
  faults @5 :List(FaultEntry);
  revision @6 :UInt64;
  errors @7 :UInt64;
  playQueueDropped @8 :UInt64;
  lastError @9 :LastError;
  shardLoss @10 :ShardLoss;
  roomLoss @11 :RoomLoss;

  struct CapabilityEntry {
    name @0 :Text;
    value @1 :Capability;
  }

  struct FaultEntry {
    name @0 :Text;
    value @1 :Fault;
  }

  struct LastError {
    stage @0 :Text;
    message @1 :Fault;
    count @2 :UInt64;
    revision @3 :UInt64;
  }

  struct ShardLoss {
    telemetryGaps @0 :UInt64;
    invalidTelemetry @1 :UInt64;
    generationRejected @2 :UInt64;
    sequenceRejected @3 :UInt64;
    replyDropped @4 :UInt64;
    relayDropped @5 :UInt64;
  }

  struct RoomLoss {
    stdoutDropped @0 :UInt64;
  }
}

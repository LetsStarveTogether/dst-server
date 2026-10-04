@0x9b3689c803634902;

using BoolValue = import "room.capnp".BoolValue;

struct EventBody {
  union {
    invalid @0 :Void;
    clientAuthenticated @1 :ClientData;
    clientDisconnected @2 :ClientData;
    entityDeath @3 :EntityDeathData;
    playerActionPerformed @4 :ActionPerformedData;
    playerAte @5 :AteData;
    playerCombatContact @6 :CombatContactData;
    playerConditionChanged @7 :ConditionData;
    playerCrafted @8 :CraftedData;
    playerCreatureMurdered @9 :CreatureMurderedData;
    playerDiceRolled @10 :DiceRolledData;
    playerDishHarvested @11 :DishHarvestedData;
    playerFinishedWork @12 :FinishedWorkData;
    playerFished @13 :FishedData;
    playerGhosted @14 :GhostedData;
    playerHarvested @15 :HarvestedData;
    playerIncident @16 :IncidentData;
    playerItemDeployed @17 :ItemDeployedData;
    playerLoaded @18 :PlayerLoadedData;
    playerMigrationStarted @19 :MigrationStartedData;
    playerPicked @20 :PickedData;
    playerPlanted @21 :PlantedData;
    playerPublicChat @22 :PublicChatData;
    playerRecipeUnlocked @23 :RecipeUnlockedData;
    playerRevivalBound @24 :RevivalBoundData;
    playerRevived @25 :RevivedData;
    playerShardLeft @26 :PlayerData;
    playerTraded @27 :TradedData;
    serverPauseChanged @28 :PauseData;
    serverPresence @29 :PresenceData;
    voteResult @30 :VoteResultData;
    voteStarted @31 :VoteStartedData;
    worldDaywalkerDefeated @32 :DaywalkerDefeatedData;
    worldRiftChanged @33 :RiftChangedData;
    worldRiftUnlocked @34 :RiftUnlockedData;
    worldStateChanged @35 :StateData;
  }
}

# A null pointer denotes None. Zero, false and empty text remain distinct.
struct FiniteNumber {
  union {
    invalid @0 :Void;
    signed @1 :Int64;
    unsigned @2 :UInt64;
    float @3 :Float64;
    decimal @4 :Text; # Exact decimal when no native scalar preserves the value.
  }
}

struct Position {
  x @0 :FiniteNumber;
  y @1 :FiniteNumber;
  z @2 :FiniteNumber;
}

struct EntityRef {
  guid @0 :UInt64;
  prefab @1 :Text;
  userid @2 :Text;
}

struct ClientData { userid @0 :Text; }
struct PlayerData { player @0 :EntityRef; }

struct EntityDeathData {
  victim @0 :EntityRef;
  afflicter @1 :EntityRef;
  attributedUserid @2 :Text;
  isEpic @3 :Bool;
  cause @4 :Text;
  corpsing @5 :Bool;
  ageSeconds @6 :FiniteNumber;
  position @7 :Position;
}

struct ActionPerformedData {
  player @0 :EntityRef;
  actionId @1 :Text;
  target @2 :EntityRef;
  item @3 :Text;
}

struct AteData {
  player @0 :EntityRef;
  food @1 :Text;
  feeder @2 :EntityRef;
}

struct CombatContactData {
  source @0 :EntityRef;
  target @1 :EntityRef;
  kind @2 :CombatContactKind;
  weapon @3 :Text;
}

enum CombatContactKind {
  pvp @0;
  epic @1;
  ordinary @2;
}

struct ConditionData {
  player @0 :EntityRef;
  union {
    invalid @1 :Void;
    fireDamage @2 :Bool;
    freezing @3 :Bool;
    lunarBurn @4 :Bool;
    overheating @5 :Bool;
    sanity @6 :ConditionState;
    starving @7 :Bool;
  }
}

enum ConditionState {
  sane @0;
  insane @1;
  enlightened @2;
}

struct CraftedData {
  player @0 :EntityRef;
  recipe @1 :Text;
  kind @2 :CraftedKind;
  item @3 :Text;
}

enum CraftedKind {
  item @0;
  structure @1;
}

struct CreatureMurderedData {
  player @0 :EntityRef;
  victim @1 :Text;
  count @2 :UInt64;
  negligent @3 :Bool;
  incinerated @4 :Bool;
}

struct DiceRolledData {
  max @0 :UInt64;
  name @1 :Text;
  prefab @2 :Text;
  rolls @3 :List(UInt64);
  userid @4 :Text;
}

struct DishHarvestedData {
  player @0 :EntityRef;
  product @1 :Text;
  chefUserid @2 :Text;
}

struct FinishedWorkData {
  actionId @0 :Text;
  player @1 :EntityRef;
  target @2 :EntityRef;
}

struct FishedData {
  fish @0 :Text;
  method @1 :FishedMethod;
  player @2 :EntityRef;
}

enum FishedMethod {
  inland @0;
  ocean @1;
}

struct GhostedData {
  corpse @0 :Bool;
  player @1 :EntityRef;
}

struct HarvestedData {
  player @0 :EntityRef;
  source @1 :EntityRef;
}

struct IncidentData {
  kind @0 :IncidentKind;
  player @1 :EntityRef;
}

enum IncidentKind { washedAshore @0; }

struct ItemDeployedData {
  player @0 :EntityRef;
  item @1 :Text;
  position @2 :Position;
}

struct PlayerLoadedData {
  player @0 :EntityRef;
  isGhost @1 :Bool;
  ageSeconds @2 :FiniteNumber;
}

struct MigrationStartedData {
  player @0 :EntityRef;
  destinationShardId @1 :Text;
}

struct PickedData {
  player @0 :EntityRef;
  source @1 :Text;
  count @2 :UInt64;
}

struct PlantedData {
  player @0 :EntityRef;
  position @1 :Position;
}

struct PublicChatData {
  userid @0 :Text;
  name @1 :Text;
  prefab @2 :Text;
  message @3 :Text;
  emote @4 :Bool;
}

struct RecipeUnlockedData {
  player @0 :EntityRef;
  recipe @1 :Text;
}

struct RevivalBoundData {
  player @0 :EntityRef;
  source @1 :Text;
}

struct RevivedData {
  player @0 :EntityRef;
  method @1 :RevivedMethod;
  reviver @2 :EntityRef;
  ageSeconds @3 :FiniteNumber;
}

enum RevivedMethod {
  ghost @0;
  corpse @1;
  charlie @2;
}

struct TradedData {
  player @0 :EntityRef;
  giver @1 :EntityRef;
  item @2 :Text;
}

struct PauseData {
  union {
    invalid @0 :Void;
    server @1 :Server;
    simulation @2 :Bool;
  }

  struct Server {
    autopause @0 :Bool;
    gameautopause @1 :Bool;
    pause @2 :Bool;
    source @3 :Text;
  }
}

struct PresenceData {
  clients @0 :List(Text);
  players @1 :List(PresencePlayer);
  world @2 :PresenceWorld;
  reason @3 :PresenceReason;
}

struct PresencePlayer {
  userid @0 :Text;
  prefab @1 :Text;
  loaded @2 :BoolValue;
  isGhost @3 :Bool;
}

struct PresenceWorld {
  season @0 :Text;
  phase @1 :Text;
  moonphase @2 :Text;
  nightmarephase @3 :Text;
  israining @4 :BoolValue;
  issnowing @5 :BoolValue;
  isacidraining @6 :BoolValue;
  islunarhailing @7 :BoolValue;
  lunarRiftsEnabled @8 :BoolValue;
  shadowRiftsEnabled @9 :BoolValue;
}

enum PresenceReason {
  startup @0;
  periodic @1;
}

struct VoteStartedData {
  command @0 :Text;
  starterUserid @1 :Text;
  targetUserid @2 :Text;
}

struct VoteResultData {
  vote @0 :VoteStartedData;
  passed @1 :Bool;
}

struct DaywalkerDefeatedData { shardId @0 :Text; }

struct RiftChangedData {
  active @0 :Bool;
  rift @1 :EntityRef;
}

struct RiftUnlockedData { kind @0 :RiftUnlockedKind; }

enum RiftUnlockedKind {
  lunar @0;
  shadow @1;
}

struct StateData {
  union {
    invalid @0 :Void;
    cavemoonphase @1 :Text;
    cavephase @2 :Text;
    cycles @3 :UInt64;
    isacidraining @4 :Bool;
    islunarhailing @5 :Bool;
    israining @6 :Bool;
    issnowing @7 :Bool;
    moonphase @8 :Text;
    nightmarephase @9 :Text;
    phase @10 :Text;
    season @11 :Text;
  }
}

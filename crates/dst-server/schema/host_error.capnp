@0xff084055d468a7c0;

using Room = import "room.capnp";

# Only public facts about a failure can be forwarded by a Host.
struct Failure {
  code @0 :Room.ErrorCode;
  message @1 :Text;
  details @2 :Room.PublicError;
}

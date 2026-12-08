@0xea731717a2c638bb;

using Base = import "room.capnp";
using Reply = import "room_reply.capnp".Reply;

struct Outcome {
  union {
    reply @0 :Reply;
    error @1 :Base.Error;
  }
}

struct Description {
  methods @0 :List(Method);

  enum Scope { room @0; shard @1; both @2; }
  struct Method {
    name @0 :Text;
    mutation @1 :Bool;
    scope @2 :Scope;
    defaultTimeout @3 :Float64;
    argumentsSchema @4 :Base.Value;
  }
}

interface Room @0xd24c1f3bd8491693 {
  call @0 (request :Base.Envelope) -> (result :Outcome);
  describe @1 () -> (result :Description);
  subscribe @2 (kind :Base.StreamKind) -> (subscription :Base.Subscription);
}

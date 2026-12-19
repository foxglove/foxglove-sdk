@0xf676bf19d9385f8f;

using Sensor = import "sensor.capnp".Sensor;

struct Telemetry {
  struct Reading {
    sensor @0 :Sensor;
    samples @1 :List(Int32);
  }
}

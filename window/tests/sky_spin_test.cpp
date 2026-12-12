// The galaxy's coast after a drag: real-time exponential decay, the same at any frame rate.
#include "sky_spin.h"

#include <algorithm>
#include <cmath>
#include <cstdio>

using namespace linkapp;

namespace {

  int failures = 0;

  void expect(bool ok, const char* what) {
    if (ok) return;
    std::fprintf(stderr, "FAIL: %s\n", what);
    ++failures;
  }

  bool near(float a, float b, float relative) {
    return std::abs(a - b) <= relative * std::max(std::abs(a), std::abs(b));
  }

  struct Coast {
    float speed;
    float turn;
  };

  // Steps the coast by whole frames of stepMs, as a render loop that moves by the speed of the frame's interval.
  Coast coast(float perMs, float stepMs, float totalMs) {
    Coast c{perMs, 0.0F};
    for (int i = 0, frames = static_cast<int>(std::lround(totalMs / stepMs)); i < frames; ++i) {
      c.turn += spin::turnAfter(c.speed, stepMs);
      c.speed = spin::speedAfter(c.speed, stepMs);
    }
    return c;
  }

}

int main() {
  const float release = 5.5F / 1000.0F;

  for (const float totalMs : {500.0F, 2000.0F, 4000.0F}) {
    const Coast at60 = coast(release, 1000.0F / 60.0F, totalMs);
    const Coast at120 = coast(release, 1000.0F / 120.0F, totalMs);
    expect(near(at60.speed, at120.speed, 0.01F), "60 and 120 Hz leave the same speed");
    expect(near(at60.turn, at120.turn, 0.01F), "60 and 120 Hz turn the same angle");
  }

  expect(spin::speedAfter(release, 4000.0F) * 1000.0F > 0.04F, "a 5.5 rad/s release still moves after 4 s");
  expect(spin::speedAfter(release, 8000.0F) < spin::kMinPerMs, "a 5.5 rad/s release has stopped by 8 s");
  expect(spin::stopMs(release) > 4000.0F && spin::stopMs(release) < 8000.0F, "the stop time of a 5.5 rad/s release is 4 to 8 s");
  expect(near(spin::kMinPerMs * 1000.0F, 1.2e-3F, 0.001F), "the stop speed is 1.2e-3 rad/s");
  expect(near(spin::speedAfter(1.0F, spin::kFrameMs), 0.98058F, 1e-4F), "the decay per 60 Hz frame is 0.98058");
  expect(near(spin::turnAfter(release, spin::stopMs(release)), release * spin::kTauMs, 0.01F), "the whole coast is speed times tau");
  expect(spin::stopMs(spin::kMinPerMs * 0.5F) == 0.0F, "a speed under the stop speed does not coast");

  return failures == 0 ? 0 : 1;
}

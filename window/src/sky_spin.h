#pragma once

#include <cmath>

namespace linkapp::spin {

  // After a drag the turn speed decays exponentially in real time: times exp(-dt / kTauMs) over any dt, until it is
  // below kMinPerMs. The Android galaxy (GalaxyModel.kt COAST_TAU_S, COAST_MIN_PER_S) coasts by the same rule.
  constexpr float kFrameMs = 1000.0F / 60.0F;
  constexpr float kTauMs = 850.0F;
  constexpr float kMinPerFrame = 2e-5F;
  constexpr float kMinPerMs = kMinPerFrame / kFrameMs;

  // The speed left after tMs, from the speed v (any unit).
  inline float speedAfter(float v, float tMs) {
    return v * std::exp(-tMs / kTauMs);
  }

  // The turn carried over tMs, from the speed v per ms.
  inline float turnAfter(float v, float tMs) {
    return v * kTauMs * (1.0F - std::exp(-tMs / kTauMs));
  }

  // The time from the speed v (rad per ms) until it is below kMinPerMs.
  inline float stopMs(float v) {
    return v > kMinPerMs ? kTauMs * std::log(v / kMinPerMs) : 0.0F;
  }

}

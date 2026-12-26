package org.andromeda.link.calls

import android.telephony.TelephonyManager
import org.andromeda.link.core.domain.CallState
import org.junit.Assert.assertEquals
import org.junit.Test

class CallStateTest {
    @Test
    fun aCallUnderWayAsTheAppStartsIsNotIdle() {
        assertEquals(CallState.Ringing, callState(TelephonyManager.CALL_STATE_RINGING))
        assertEquals(CallState.Active, callState(TelephonyManager.CALL_STATE_OFFHOOK))
        assertEquals(CallState.Idle, callState(TelephonyManager.CALL_STATE_IDLE))
    }
}

package org.andromeda.link.screen

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import org.andromeda.link.LinkApplication

/**
 * Shows Android's screen capture prompt and hands its answer to [ScreenCapture]; nothing of its own on screen. The
 * microphone permission, which playback capture needs for the mirror's sound, is asked first; without it the mirror
 * is silent.
 */
class CaptureConsentActivity : ComponentActivity() {
    private val microphone = registerForActivityResult(ActivityResultContracts.RequestPermission()) { askCapture() }

    private val consent =
        registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
            val desktop = intent.getStringExtra(ScreenMirror.EXTRA_DESKTOP)
            val mode = CaptureMode.of(intent.getStringExtra(ScreenCapture.EXTRA_MODE))
            val data = result.data
            when {
                desktop == null -> Unit
                result.resultCode == Activity.RESULT_OK && data != null -> ScreenCapture.start(this, desktop, mode, result.resultCode, data)
                else -> (application as LinkApplication).container.screen.refuse(desktop, "declined on the phone", mode)
            }
            finish()
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) return
        // Another request may have been allowed since this one's notification came up.
        val desktop = intent.getStringExtra(ScreenMirror.EXTRA_DESKTOP)
        val mode = CaptureMode.of(intent.getStringExtra(ScreenCapture.EXTRA_MODE))
        if (desktop != null && (application as LinkApplication).container.screen.refuseWhileCapturing(desktop, mode)) {
            finish()
            return
        }
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            askCapture()
        } else {
            microphone.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    private fun askCapture() {
        val projections = getSystemService(MediaProjectionManager::class.java)
        // The desktop mirrors the whole screen; asking for it spares the user Android's "a single app" choice.
        val prompt =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                projections.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
            } else {
                projections.createScreenCaptureIntent()
            }
        consent.launch(prompt)
    }
}

package org.andromeda.link.files

import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import org.andromeda.link.LinkApplication
import org.andromeda.link.R
import org.andromeda.link.capture.desktopName
import org.andromeda.link.core.data.MediaAccess
import org.andromeda.link.core.domain.SharingAsk
import org.andromeda.link.ui.kit.Capsule
import org.andromeda.link.ui.kit.CapsuleKind
import org.andromeda.link.ui.kit.Sheet
import org.andromeda.link.ui.theme.LinkTheme

/**
 * Prompts the user to turn on Files (`browse`) for a desktop, asking for All files access first when missing, or Apps
 * (`apps`), which needs no access from Android.
 */
class SharingAskActivity : ComponentActivity() {
    private val container get() = (application as LinkApplication).container
    private val requests get() = container.sharingRequests
    private var answered = false
    private var inSettings = false

    private val askFiles =
        registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
            finishWith(canOpen())
        }

    /** Photos alone still give the desktop something to open, so declining All files access keeps them. */
    private fun canOpen() = container.files.mediaAccess() != MediaAccess.None

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean(STATE_IN_SETTINGS, inSettings)
    }

    override fun onRestart() {
        super.onRestart()
        if (inSettings) finishWith(canOpen())
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState?.getBoolean(STATE_IN_SETTINGS) == true) {
            finishWith(canOpen())
            return
        }
        val desktopId = intent.getStringExtra(SharingRequests.EXTRA_DESKTOP)
        val feature = feature()
        if (desktopId == null || feature == null) {
            finish()
            return
        }
        if (intent.getBooleanExtra(EXTRA_ASKED, false)) {
            if (savedInstanceState == null) allow()
            return
        }
        val name = desktopName(container.repository, desktopId)
        setContent {
            LinkTheme {
                Box(Modifier.fillMaxSize()) {
                    Sheet(
                        open = true,
                        onDismiss = { finish() },
                        title = stringResource(SharingRequests.titleOf(feature), name),
                        subtitle = stringResource(SharingRequests.bodyOf(feature), name),
                    ) {
                        Capsule(
                            stringResource(R.string.sharing_ask_allow),
                            { allow() },
                            Modifier.fillMaxWidth(),
                            kind = CapsuleKind.Primary,
                            large = true,
                        )
                        Capsule(
                            stringResource(R.string.sharing_ask_deny),
                            { finishWith(false) },
                            Modifier.fillMaxWidth(),
                            large = true,
                        )
                    }
                }
            }
        }
    }

    private fun feature() = intent.getStringExtra(SharingRequests.EXTRA_FEATURE)

    private fun allow() {
        val permissions = PhoneFiles.allFilesPermissions
        when {
            feature() == SharingRequests.FEATURE_APPS -> finishWith(true)
            container.files.allFiles() -> finishWith(true)
            permissions.isNotEmpty() -> askFiles.launch(permissions)
            else -> {
                inSettings = true
                startActivity(PhoneFiles.allFilesSettings(this))
            }
        }
    }

    private fun finishWith(allowed: Boolean) {
        if (answered) return
        answered = true
        val (desktopId, feature) = intent.getStringExtra(SharingRequests.EXTRA_DESKTOP) to feature()
        if (desktopId != null && feature != null) requests.answer(desktopId, feature, allowed)
        finish()
    }

    companion object {
        private const val EXTRA_ASKED = "asked"
        private const val STATE_IN_SETTINGS = "in_settings"

        fun intent(
            context: Context,
            ask: SharingAsk,
            asked: Boolean,
        ): Intent =
            Intent(context, SharingAskActivity::class.java)
                .putExtra(SharingRequests.EXTRA_DESKTOP, ask.desktopId)
                .putExtra(SharingRequests.EXTRA_FEATURE, ask.feature)
                .putExtra(EXTRA_ASKED, asked)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}

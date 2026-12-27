// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.view.View
import android.view.Window
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.AnimatedContentTransitionScope.SlideDirection
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewmodel.compose.LocalViewModelStoreOwner
import androidx.lifecycle.viewmodel.compose.rememberViewModelStoreOwner
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navArgument
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.latchat.Latchat
import uniffi.latchat.LatchatException
import java.util.UUID

private const val MAX_INVITE_LENGTH = 1000
private const val PARALLAX = 4

class MainActivity : ComponentActivity() {
    private val opened = MutableStateFlow<Intent?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        window.protect()
        if (savedInstanceState == null) opened.value = intent
        setContent { Theme { Surface { Protected { App(opened) } } } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        opened.value = intent
    }

    override fun onStart() {
        super.onStart()
        latchat.enterForeground()
    }

    override fun onStop() {
        latchat.leaveForeground()
        super.onStop()
    }
}

fun Window.protect() {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
        // Overlays of other apps could catch taps and passwords.
        setHideOverlayWindows(true)
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
        // Keeps spyware with accessibility access from reading chats and passwords.
        decorView.setAccessibilityDataSensitive(View.ACCESSIBILITY_DATA_SENSITIVE_YES)
    }
}

@Composable
private fun Theme(content: @Composable () -> Unit) {
    val context = LocalContext.current
    val isDark = isSystemInDarkTheme()
    val surfaces = when {
        Build.VERSION.SDK_INT < Build.VERSION_CODES.S ->
            if (isDark) darkColorScheme() else lightColorScheme()

        isDark -> dynamicDarkColorScheme(context)

        else -> dynamicLightColorScheme(context)
    }
    MaterialTheme(surfaces.withGreen(isDark), content = content)
}

private fun ColorScheme.withGreen(isDark: Boolean): ColorScheme {
    if (isDark) {
        return copy(
            primary = Color(0xFF4FE0C0),
            onPrimary = Color(0xFF04302B),
            primaryContainer = Color(0xFF0F4C57),
            onPrimaryContainer = Color(0xFFD3F7EF),
            secondaryContainer = Color(0xFF1F434B),
            onSecondaryContainer = Color(0xFFD3E8E8),
        )
    }
    return copy(
        primary = Color(0xFF0B6B62),
        onPrimary = Color.White,
        primaryContainer = Color(0xFFC5F3E9),
        onPrimaryContainer = Color(0xFF06302F),
        secondaryContainer = Color(0xFFD3E8E8),
        onSecondaryContainer = Color(0xFF0A2A31),
    )
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun Protected(content: @Composable () -> Unit) {
    val application = LocalContext.current.latchat
    val window = LocalActivity.current?.window
    val settings by application.settings.collectAsState()
    val hidesScreen = hidesScreen()
    LaunchedEffect(hidesScreen) {
        // Keeps chats out of screenshots, recordings and the app switcher.
        val flag = WindowManager.LayoutParams.FLAG_SECURE
        window?.setFlags(if (hidesScreen) flag else 0, flag)
    }

    val allowsLearning = settings?.allowsKeyboardLearning == true
    InterceptPlatformTextInput(
        interceptor = { request, next ->
            next.startInputMethod { information ->
                request.createInputConnection(information).also {
                    if (!allowsLearning) {
                        information.imeOptions = information.imeOptions or
                            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
                    }
                }
            }
        },
        content = content,
    )
}

@Composable
fun hidesScreen(): Boolean {
    val settings by LocalContext.current.latchat.settings.collectAsState()
    return !BuildConfig.DEBUG && settings?.allowsScreenshots != true
}

@Composable
private fun App(opened: MutableStateFlow<Intent?>) {
    val application = LocalContext.current.latchat
    val isLocked by application.isLocked.collectAsState()
    val hasOtherVersion by application.hasOtherVersion.collectAsState()
    val call by application.call.collectAsState()
    val endedCall by application.endedCall.collectAsState()

    if (hasOtherVersion) return OtherVersionScreen()
    if (isLocked) return UnlockScreen(call != null)
    Unlocked(opened)
    call?.let { CallScreen(it) } ?: endedCall?.let { CallScreen(it) }
}

@Composable
private fun Unlocked(opened: MutableStateFlow<Intent?>) {
    val application = LocalContext.current.latchat
    var isReady by remember { mutableStateOf<Boolean?>(null) }
    LaunchedEffect(Unit) {
        isReady = withContext(Dispatchers.IO) { application.core.hasBridges() }
    }

    when (isReady) {
        null -> Unit

        false -> SetupScreen { isReady = true }

        // Forgets what the screens have loaded as soon as the app locks.
        true -> CompositionLocalProvider(
            LocalViewModelStoreOwner provides rememberViewModelStoreOwner(),
        ) {
            Main(opened)
        }
    }
}

@Composable
private fun Main(opened: MutableStateFlow<Intent?>) {
    val context = LocalContext.current
    val navigation = rememberNavController()
    val intent by opened.collectAsState()

    LaunchedEffect(Unit) { ConnectionService.start(context) }
    LaunchedEffect(intent) {
        // Any app can start this activity, but only our notifications know the token.
        val isOwn = intent?.getStringExtra(EXTRA_TOKEN) == context.latchat.intentToken
        val conversation =
            intent?.takeIf { isOwn }?.getLongExtra(EXTRA_CONVERSATION, 0) ?: 0
        val invite = intent?.takeIf { it.action == Intent.ACTION_SEND }
            ?.getStringExtra(Intent.EXTRA_TEXT)
            ?.take(MAX_INVITE_LENGTH)
        opened.value = null
        if (conversation != 0L) {
            navigation.navigate("chat/$conversation") { popUpTo("conversations") }
        }
        if (invite != null) {
            navigation.navigate("invite?received=${Uri.encode(invite)}")
        }
    }

    Screens(navigation)
}

@Composable
private fun Screens(navigation: NavHostController) {
    val id = listOf(navArgument("id") { type = NavType.LongType })
    val startAt = navArgument("startAt") { defaultValue = 0 }
    val received = listOf(navArgument("received") { nullable = true })
    // Unlike popBackStack, this never removes the last screen.
    val back: () -> Unit = { navigation.navigateUp() }
    val home: () -> Unit = { navigation.popBackStack("conversations", false) }
    val open: (String) -> Unit = { route ->
        navigation.navigate(route) { launchSingleTop = true }
    }
    val invite = { open("invite") }

    NavHost(
        navigation,
        "conversations",
        enterTransition = { slideIntoContainer(SlideDirection.Start) },
        exitTransition = {
            slideOutOfContainer(SlideDirection.Start) { it / PARALLAX }
        },
        popEnterTransition = { slideIntoContainer(SlideDirection.End) { it / PARALLAX } },
        popExitTransition = { slideOutOfContainer(SlideDirection.End) },
    ) {
        composable("conversations") { ConversationsScreen(open) }
        composable("invite?received={received}", received) { entry ->
            InviteScreen(entry.arguments?.getString("received"), back)
        }
        composable("bridges") { SetupScreen(back) }
        composable("settings") { SettingsScreen(back, open) }
        composable("key") { KeyScreen(back) }
        composable("devices") { DevicesScreen(back) }
        composable("servers") { ServersScreen(back) }
        composable("lock") { LockSettingsScreen(back) }
        composable("group") {
            NewGroupScreen(back, invite) { group ->
                home()
                open("chat/$group")
            }
        }
        composable("search") { SearchScreen(back, open) }
        composable("chat/{id}?startAt={startAt}", id + startAt) { entry ->
            val arguments = entry.arguments!!
            ChatScreen(arguments.getLong("id"), arguments.getInt("startAt"), back, open)
        }
        composable("poll/{id}", id) { entry ->
            NewPollScreen(entry.arguments!!.getLong("id"), back)
        }
        composable("forward/{id}", id) { entry ->
            ForwardScreen(entry.arguments!!.getLong("id"), back, invite)
        }
        composable("details/{id}", id) { entry ->
            DetailsScreen(entry.arguments!!.getLong("id"), back, home, invite)
        }
    }
}

private class Observed<T>(initial: T) : ViewModel() {
    val value = mutableStateOf(initial)
}

// Keeps the last value while the screen is on the back stack, so that it does not start
// empty when somebody goes back to it.
@Composable
fun <T> observe(initial: T, vararg keys: Any?, load: (Latchat) -> T): State<T> {
    val application = LocalContext.current.latchat
    val version by application.changes.collectAsState()
    val key = rememberSaveable { "${UUID.randomUUID()}" }
    val observed = viewModel(key = key) { Observed(initial) }
    LaunchedEffect(version, *keys) {
        observed.value.value = withContext(Dispatchers.IO) { load(application.core) }
    }
    return observed.value
}

@Composable
fun rememberAction(): ((suspend (Latchat) -> Unit) -> Unit) {
    val application = LocalContext.current.latchat
    return remember {
        { action ->
            application.scope.launch {
                try {
                    action(application.core)
                } catch (error: LatchatException) {
                    application.toast(R.string.failed, error.message)
                }
            }
        }
    }
}

suspend fun LatchatApplication.toast(text: Int, vararg values: Any?) =
    withContext(Dispatchers.Main) {
        val message = getString(text, *values)
        Toast.makeText(this@toast, message, Toast.LENGTH_LONG).show()
    }

package dev.tn3w.latchat

import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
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

class MainActivity : ComponentActivity() {
    private val opened = MutableStateFlow<Intent?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (!BuildConfig.DEBUG) {
            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
        if (savedInstanceState == null) opened.value = intent
        setContent { Theme { Surface { App(opened) } } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        opened.value = intent
    }

    override fun onStart() {
        super.onStart()
        setForeground(true)
    }

    override fun onStop() {
        setForeground(false)
        super.onStop()
    }

    private fun setForeground(isForeground: Boolean) {
        latchat.scope.launch { latchat.core.setForeground(isForeground) }
    }
}

@Composable
private fun Theme(content: @Composable () -> Unit) {
    val context = LocalContext.current
    val isDark = isSystemInDarkTheme()
    val colors = when {
        Build.VERSION.SDK_INT < Build.VERSION_CODES.S ->
            if (isDark) darkColorScheme() else lightColorScheme()
        isDark -> dynamicDarkColorScheme(context)
        else -> dynamicLightColorScheme(context)
    }
    MaterialTheme(colors, content = content)
}

@Composable
private fun App(opened: MutableStateFlow<Intent?>) {
    val application = LocalContext.current.latchat
    var isReady by remember { mutableStateOf<Boolean?>(null) }
    LaunchedEffect(Unit) {
        isReady = withContext(Dispatchers.IO) { application.core.hasBridges() }
    }

    when (isReady) {
        null -> Unit
        false -> SetupScreen { isReady = true }
        true -> Main(opened)
    }
}

@Composable
private fun Main(opened: MutableStateFlow<Intent?>) {
    val context = LocalContext.current
    val navigation = rememberNavController()
    val intent by opened.collectAsState()
    val call by context.latchat.call.collectAsState()

    LaunchedEffect(Unit) { ConnectionService.start(context) }
    LaunchedEffect(intent) {
        val conversation = intent?.getLongExtra(EXTRA_CONVERSATION, 0) ?: 0
        val invite = intent?.dataString
        opened.value = null
        if (conversation != 0L) navigation.navigate("chat/$conversation")
        if (invite != null) navigation.navigate("invite?received=$invite")
    }

    Screens(navigation)
    call?.let { CallScreen(it) }
}

@Composable
private fun Screens(navigation: NavHostController) {
    val id = listOf(navArgument("id") { type = NavType.LongType })
    val received = listOf(navArgument("received") { nullable = true })
    val back: () -> Unit = { navigation.popBackStack() }
    val home: () -> Unit = { navigation.popBackStack("conversations", false) }

    NavHost(navigation, "conversations") {
        composable("conversations") { ConversationsScreen(navigation::navigate) }
        composable("invite?received={received}", received) { entry ->
            InviteScreen(entry.arguments?.getString("received"), back)
        }
        composable("bridges") { SetupScreen(back) }
        composable("group") { NewGroupScreen(back) }
        composable("chat/{id}", id) { entry ->
            ChatScreen(entry.arguments!!.getLong("id"), back, navigation::navigate)
        }
        composable("details/{id}", id) { entry ->
            DetailsScreen(entry.arguments!!.getLong("id"), back, home)
        }
    }
}

@Composable
fun <T> observe(initial: T, vararg keys: Any?, load: (Latchat) -> T): State<T> {
    val application = LocalContext.current.latchat
    val version by application.changes.collectAsState()
    return produceState(initial, version, *keys) {
        value = withContext(Dispatchers.IO) { load(application.core) }
    }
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
                    val text = application.getString(R.string.failed, error.message)
                    application.toast(text)
                }
            }
        }
    }
}

suspend fun LatchatApplication.toast(text: String) = withContext(Dispatchers.Main) {
    Toast.makeText(this@toast, text, Toast.LENGTH_LONG).show()
}

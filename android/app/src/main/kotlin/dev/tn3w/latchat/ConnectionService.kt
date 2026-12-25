package dev.tn3w.latchat

import android.Manifest.permission.CAMERA
import android.Manifest.permission.RECORD_AUDIO
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.ConnectionStatus
import uniffi.latchat.LatchatException

class ConnectionService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private val notifications by lazy { Notifications(this) }
    private val wakeLock by lazy {
        getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "latchat:connection")
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        show(latchat.connection.value, null)
        wakeLock.acquire()
        scope.launch {
            combine(latchat.connection, latchat.call, ::Pair).collect { (status, call) ->
                show(status, call)
            }
        }
        scope.launch(Dispatchers.IO) { connect() }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_STICKY

    override fun onDestroy() {
        scope.cancel()
        wakeLock.release()
        super.onDestroy()
    }

    private suspend fun connect() {
        try {
            latchat.core.connect()
        } catch (error: LatchatException) {
            latchat.toast(getString(R.string.failed, error.message))
        }
    }

    private fun show(status: ConnectionStatus, call: CallStatus?) {
        val notification = notifications.connection(describe(status))
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(CONNECTION_NOTIFICATION, notification)
            return
        }
        startForeground(CONNECTION_NOTIFICATION, notification, serviceTypes(call))
    }

    private fun serviceTypes(call: CallStatus?): Int {
        var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        if (call == null || call.state == CallState.INCOMING) return types

        if (checkSelfPermission(RECORD_AUDIO) == PERMISSION_GRANTED) {
            types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        }
        if (call.video && checkSelfPermission(CAMERA) == PERMISSION_GRANTED) {
            types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
        }
        return types
    }

    companion object {
        fun start(context: Context) {
            context.startForegroundService(Intent(context, ConnectionService::class.java))
        }
    }
}

fun Context.describe(status: ConnectionStatus) = when (status) {
    is ConnectionStatus.Offline -> getString(R.string.no_answer)
    is ConnectionStatus.Connecting ->
        getString(R.string.connecting, status.percent.toInt())
    is ConnectionStatus.Online -> getString(R.string.connected)
}

class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val pending = goAsync()
        context.latchat.scope.launch {
            if (context.latchat.core.hasBridges()) ConnectionService.start(context)
            pending.finish()
        }
    }
}

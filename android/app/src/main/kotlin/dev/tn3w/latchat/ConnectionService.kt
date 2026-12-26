// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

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
import kotlinx.coroutines.flow.first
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
            combine(latchat.connection, latchat.call, latchat.isLocked, ::Triple)
                .collect { (status, call) -> show(status, call) }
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
        latchat.isLocked.first { latchat.unlockWithoutPrompt() || !it }
        try {
            latchat.core.connect()
        } catch (error: LatchatException) {
            latchat.toast(R.string.failed, error.message)
        }
    }

    private fun show(status: ConnectionStatus, call: CallStatus?) {
        val isClosed = latchat.vault.lock != Lock.NONE && latchat.settings.value == null
        val text = if (isClosed) getString(R.string.closed) else describe(status)
        val notification = notifications.connection(text)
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

private val STARTING_ACTIONS =
    setOf(Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED)

class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action !in STARTING_ACTIONS) return
        val pending = goAsync()
        context.latchat.scope.launch {
            val application = context.latchat
            val isClosed = !application.unlockWithoutPrompt()
            val isUsed = isClosed || application.core.hasBridges()
            if (isUsed) ConnectionService.start(context)
            pending.finish()
        }
    }
}

package dev.agentengine.host

import android.app.Application
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

class AgentForegroundService : Service() {

    companion object {
        private const val TAG = "AgentForegroundService"
        private const val CHANNEL_ID = "agent_engine_control_plane"
        private const val NOTIFICATION_ID = 1001

        const val ACTION_START = "dev.agentengine.host.action.START_ENGINE"
        const val ACTION_STOP = "dev.agentengine.host.action.STOP_ENGINE"
        const val ACTION_PURGE_MEMORY = "dev.agentengine.host.action.PURGE_MEMORY"
        const val ACTION_ENGINE_STATE = "dev.agentengine.host.action.ENGINE_STATE"

        const val EXTRA_CONFIG_JSON = "extra_config_json"
        const val EXTRA_RUNNING = "extra_running"
        const val EXTRA_PORT = "extra_port"
        const val EXTRA_PASSWORD = "extra_password"
        const val EXTRA_ERROR = "extra_error"

        const val MSG_GET_STATE = 1
        const val MSG_STATE_REPLY = 2
    }

    // JNI entry points implemented by libagent_core.so (loaded only in :engine process)
    external fun nativeStartEngine(configJson: String): String
    external fun nativeOnNetworkChanged()
    external fun nativePurgeMemory()

    private val executor: ExecutorService = Executors.newSingleThreadExecutor()
    private val mainHandler = Handler(Looper.getMainLooper())

    private var nativeLoaded = false
    @Volatile private var isRunning = false
    @Volatile private var boundPort: Int = 0
    @Volatile private var basicAuthPassword: String = ""
    @Volatile private var lastError: String? = null

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var connectivityManager: ConnectivityManager? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    private val incomingMessenger = Messenger(object : Handler(Looper.getMainLooper()) {
        override fun handleMessage(msg: Message) {
            if (msg.what == MSG_GET_STATE) {
                val replyTo = msg.replyTo ?: return
                val reply = Message.obtain(null, MSG_STATE_REPLY).apply {
                    data = stateBundle()
                }
                runCatching { replyTo.send(reply) }
            } else {
                super.handleMessage(msg)
            }
        }
    })

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
        loadNativeLibraryIfEngineProcess()
        registerNetworkCallback()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopEngineAndService()
                return START_NOT_STICKY
            }
            ACTION_PURGE_MEMORY -> {
                if (nativeLoaded) {
                    executor.execute { runCatching { nativePurgeMemory() } }
                }
                return START_STICKY
            }
            ACTION_START, null -> {
                val configJson = intent?.getStringExtra(EXTRA_CONFIG_JSON) ?: "{}"
                startEngine(configJson)
                return START_STICKY
            }
            else -> return START_STICKY
        }
    }

    override fun onBind(intent: Intent?): IBinder = incomingMessenger.binder

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (nativeLoaded && level >= TRIM_MEMORY_RUNNING_LOW) {
            executor.execute {
                runCatching { nativePurgeMemory() }
                    .onFailure { Log.w(TAG, "nativePurgeMemory failed on trimMemory($level)", it) }
            }
        }
    }

    override fun onDestroy() {
        unregisterNetworkCallback()
        releaseLocks()
        if (nativeLoaded && isRunning) {
            runCatching { nativePurgeMemory() }
        }
        isRunning = false
        boundPort = 0
        basicAuthPassword = ""
        broadcastState()
        executor.shutdownNow()
        super.onDestroy()
    }

    private fun isEngineProcess(): Boolean {
        val processName = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            Application.getProcessName()
        } else {
            runCatching {
                File("/proc/self/cmdline").readText().trim('\u0000', ' ', '\n')
            }.getOrNull()
        }
        return processName?.endsWith(":engine") == true
    }

    private fun loadNativeLibraryIfEngineProcess() {
        if (!isEngineProcess()) {
            Log.e(TAG, "Refusing to load libagent_core.so outside :engine process")
            lastError = "Service must run in :engine process"
            return
        }
        try {
            System.loadLibrary("agent_core")
            nativeLoaded = true
        } catch (e: UnsatisfiedLinkError) {
            nativeLoaded = false
            lastError = "libagent_core.so not bundled yet: ${e.message}"
            Log.w(TAG, lastError ?: "UnsatisfiedLinkError")
        }
    }

    private fun startEngine(configJson: String) {
        startForeground(NOTIFICATION_ID, buildNotification("Starting local AI engine..."))
        acquireLocks()

        if (!nativeLoaded) {
            isRunning = false
            updateNotification(lastError ?: "Native engine library unavailable")
            broadcastState()
            return
        }

        if (isRunning && boundPort > 0) {
            updateNotification("Listening on http://127.0.0.1:$boundPort")
            broadcastState()
            return
        }

        executor.execute {
            try {
                val rawResult = nativeStartEngine(configJson)
                val json = JSONObject(rawResult)
                val error = json.optString("error", "").takeIf { it.isNotEmpty() }
                val port = json.optInt("port", 0)
                val password = json.optString("password", "")

                if (error != null || port <= 0) {
                    isRunning = false
                    boundPort = 0
                    basicAuthPassword = ""
                    lastError = error ?: "Engine failed to bind a local port (response: $rawResult)"
                    mainHandler.post {
                        updateNotification("Engine error: $lastError")
                        broadcastState()
                    }
                } else {
                    isRunning = true
                    boundPort = port
                    basicAuthPassword = password
                    lastError = null
                    mainHandler.post {
                        updateNotification("Listening on http://127.0.0.1:$port")
                        broadcastState()
                    }
                }
            } catch (t: Throwable) {
                isRunning = false
                boundPort = 0
                basicAuthPassword = ""
                lastError = t.message ?: t.javaClass.simpleName
                Log.e(TAG, "nativeStartEngine threw exception", t)
                mainHandler.post {
                    updateNotification("Engine error: $lastError")
                    broadcastState()
                }
            }
        }
    }

    private fun stopEngineAndService() {
        isRunning = false
        boundPort = 0
        basicAuthPassword = ""
        lastError = null
        broadcastState()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun acquireLocks() {
        val powerManager = getSystemService(Context.POWER_SERVICE) as? PowerManager
        if (wakeLock == null && powerManager != null) {
            wakeLock = powerManager.newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK,
                "$packageName:EngineWakeLock"
            ).apply {
                setReferenceCounted(false)
                acquire()
            }
        }

        val wifiManager = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
        if (wifiLock == null && wifiManager != null) {
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            @Suppress("DEPRECATION")
            wifiLock = wifiManager.createWifiLock(mode, "$packageName:EngineWifiLock").apply {
                setReferenceCounted(false)
                acquire()
            }
        }
    }

    private fun releaseLocks() {
        runCatching {
            if (wakeLock?.isHeld == true) wakeLock?.release()
        }
        wakeLock = null

        runCatching {
            if (wifiLock?.isHeld == true) wifiLock?.release()
        }
        wifiLock = null
    }

    private fun registerNetworkCallback() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        connectivityManager = cm
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                notifyNativeNetworkChanged()
            }

            override fun onLost(network: Network) {
                notifyNativeNetworkChanged()
            }

            override fun onCapabilitiesChanged(
                network: Network,
                networkCapabilities: NetworkCapabilities
            ) {
                notifyNativeNetworkChanged()
            }
        }
        networkCallback = callback
        runCatching { cm.registerDefaultNetworkCallback(callback) }
            .onFailure { Log.w(TAG, "Failed to register NetworkCallback", it) }
    }

    private fun unregisterNetworkCallback() {
        val cm = connectivityManager
        val cb = networkCallback
        if (cm != null && cb != null) {
            runCatching { cm.unregisterNetworkCallback(cb) }
        }
        networkCallback = null
        connectivityManager = null
    }

    private fun notifyNativeNetworkChanged() {
        if (!nativeLoaded || !isRunning) return
        executor.execute {
            runCatching { nativeOnNetworkChanged() }
                .onFailure { Log.w(TAG, "nativeOnNetworkChanged failed", it) }
        }
    }

    private fun stateBundle(): Bundle = Bundle().apply {
        putBoolean(EXTRA_RUNNING, isRunning)
        putInt(EXTRA_PORT, boundPort)
        putString(EXTRA_PASSWORD, basicAuthPassword)
        putString(EXTRA_ERROR, lastError)
    }

    private fun broadcastState() {
        val intent = Intent(ACTION_ENGINE_STATE).apply {
            setPackage(packageName)
            putExtras(stateBundle())
        }
        sendBroadcast(intent)
    }

    private fun createNotificationChannel() {
        val manager = getSystemService(NotificationManager::class.java) ?: return
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Agent Engine Control Plane",
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "Keeps the local AI coding engine running in the background"
            setShowBadge(false)
        }
        manager.createNotificationChannel(channel)
    }

    private fun updateNotification(contentText: String) {
        val manager = getSystemService(NotificationManager::class.java) ?: return
        manager.notify(NOTIFICATION_ID, buildNotification(contentText))
    }

    private fun buildNotification(contentText: String): Notification {
        val openAppIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, AgentForegroundService::class.java).apply {
                action = ACTION_STOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle("Agent Engine")
            .setContentText(contentText)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(openAppIntent)
            .addAction(android.R.drawable.ic_menu_close_clear_cancel, "Stop", stopIntent)
            .build()
    }
}

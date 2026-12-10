package dev.agentengine.host

import android.Manifest
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.PowerManager
import android.provider.Settings
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.BatteryChargingFull
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import org.json.JSONObject
import java.io.File

private const val PREFS_NAME = "agent_engine_prefs"
private const val KEY_WORKSPACE_MODE = "workspace_mode"
private const val KEY_MOUNTED_PATH = "mounted_path"
private const val KEY_PROVIDER_URL = "provider_url"
private const val KEY_API_KEY = "api_key"
private const val KEY_MODEL_ID = "model_id"
private const val KEY_PROXY_URL = "proxy_url"

enum class WorkspaceMode {
    FAST_NATIVE,
    MOUNTED_STORAGE
}

class MainActivity : ComponentActivity() {

    private val isRunningState = mutableStateOf(false)
    private val portState = mutableIntStateOf(0)
    private val passwordState = mutableStateOf("")
    private val errorState = mutableStateOf<String?>(null)

    private var boundServiceMessenger: Messenger? = null
    private var isBound = false

    private val replyMessenger = Messenger(object : Handler(Looper.getMainLooper()) {
        override fun handleMessage(msg: Message) {
            if (msg.what == AgentForegroundService.MSG_STATE_REPLY) {
                applyStateBundle(msg.data)
            } else {
                super.handleMessage(msg)
            }
        }
    })

    private val serviceConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
            val messenger = Messenger(service)
            boundServiceMessenger = messenger
            isBound = true
            val query = Message.obtain(null, AgentForegroundService.MSG_GET_STATE).apply {
                replyTo = replyMessenger
            }
            runCatching { messenger.send(query) }
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            boundServiceMessenger = null
            isBound = false
        }
    }

    private val stateReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AgentForegroundService.ACTION_ENGINE_STATE) {
                applyStateBundle(intent.extras)
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()

        setContent {
            val darkTheme = isSystemInDarkTheme()
            val colorScheme = when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
                    if (darkTheme) dynamicDarkColorScheme(this) else dynamicLightColorScheme(this)
                }
                darkTheme -> darkColorScheme()
                else -> lightColorScheme()
            }

            MaterialTheme(colorScheme = colorScheme) {
                AgentHostScreen(
                    isRunning = isRunningState.value,
                    port = portState.intValue,
                    password = passwordState.value,
                    errorMessage = errorState.value,
                    onStartEngine = ::startEngineService,
                    onStopEngine = ::stopEngineService
                )
            }
        }
    }

    override fun onStart() {
        super.onStart()
        ContextCompat.registerReceiver(
            this,
            stateReceiver,
            IntentFilter(AgentForegroundService.ACTION_ENGINE_STATE),
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        // Bind with flags=0 so we only connect if :engine service is already running
        val bindIntent = Intent(this, AgentForegroundService::class.java)
        bindService(bindIntent, serviceConnection, 0)
    }

    override fun onStop() {
        if (isBound) {
            runCatching { unbindService(serviceConnection) }
            isBound = false
            boundServiceMessenger = null
        }
        runCatching { unregisterReceiver(stateReceiver) }
        super.onStop()
    }

    private fun applyStateBundle(bundle: Bundle?) {
        if (bundle == null) return
        isRunningState.value = bundle.getBoolean(AgentForegroundService.EXTRA_RUNNING, false)
        portState.intValue = bundle.getInt(AgentForegroundService.EXTRA_PORT, 0)
        passwordState.value = bundle.getString(AgentForegroundService.EXTRA_PASSWORD, "")
        errorState.value = bundle.getString(AgentForegroundService.EXTRA_ERROR)
    }

    private fun startEngineService(configJson: String) {
        errorState.value = null
        val intent = Intent(this, AgentForegroundService::class.java).apply {
            action = AgentForegroundService.ACTION_START
            putExtra(AgentForegroundService.EXTRA_CONFIG_JSON, configJson)
        }
        ContextCompat.startForegroundService(this, intent)
    }

    private fun stopEngineService() {
        val intent = Intent(this, AgentForegroundService::class.java).apply {
            action = AgentForegroundService.ACTION_STOP
        }
        startService(intent)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AgentHostScreen(
    isRunning: Boolean,
    port: Int,
    password: String,
    errorMessage: String?,
    onStartEngine: (String) -> Unit,
    onStopEngine: () -> Unit
) {
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE) }
    val nativeWorkspacesDir = remember {
        File(context.filesDir, "workspaces").apply { if (!exists()) mkdirs() }.absolutePath
    }

    var hasStorageAccess by remember { mutableStateOf(checkAllFilesAccess()) }
    var isBatteryExempt by remember { mutableStateOf(checkBatteryOptimizationExempt(context)) }

    var workspaceMode by remember {
        mutableStateOf(
            runCatching {
                WorkspaceMode.valueOf(
                    prefs.getString(KEY_WORKSPACE_MODE, WorkspaceMode.FAST_NATIVE.name)
                        ?: WorkspaceMode.FAST_NATIVE.name
                )
            }.getOrDefault(WorkspaceMode.FAST_NATIVE)
        )
    }
    var mountedPath by remember {
        mutableStateOf(
            prefs.getString(KEY_MOUNTED_PATH, "/storage/emulated/0/Documents/workspaces")
                ?: "/storage/emulated/0/Documents/workspaces"
        )
    }

    var providerUrl by remember {
        mutableStateOf(prefs.getString(KEY_PROVIDER_URL, "https://api.openai.com/v1") ?: "")
    }
    var apiKey by remember {
        mutableStateOf(prefs.getString(KEY_API_KEY, "") ?: "")
    }
    var modelId by remember {
        mutableStateOf(prefs.getString(KEY_MODEL_ID, "gpt-4o") ?: "")
    }
    var proxyUrl by remember {
        mutableStateOf(prefs.getString(KEY_PROXY_URL, "") ?: "")
    }

    val notificationPermissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { /* Permission result handled passively */ }

    // Refresh permission states when returning from Android Settings
    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                hasStorageAccess = checkAllFilesAccess()
                isBatteryExempt = checkBatteryOptimizationExempt(context)
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Agent Engine Host") }
            )
        }
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp)
        ) {
            // 1. Engine Control & Endpoint Card
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(
                    containerColor = if (isRunning) {
                        MaterialTheme.colorScheme.primaryContainer
                    } else {
                        MaterialTheme.colorScheme.surfaceVariant
                    }
                )
            ) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column {
                            Text(
                                text = if (isRunning) "Engine Running" else "Engine Stopped",
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.SemiBold
                            )
                            Text(
                                text = if (isRunning && port > 0) {
                                    "http://127.0.0.1:$port"
                                } else {
                                    "Localhost gateway inactive"
                                },
                                style = MaterialTheme.typography.bodyMedium,
                                fontFamily = FontFamily.Monospace
                            )
                        }

                        Button(
                            onClick = {
                                if (isRunning) {
                                    onStopEngine()
                                } else {
                                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                                        ContextCompat.checkSelfPermission(
                                            context,
                                            Manifest.permission.POST_NOTIFICATIONS
                                        ) != PackageManager.PERMISSION_GRANTED
                                    ) {
                                        notificationPermissionLauncher.launch(
                                            Manifest.permission.POST_NOTIFICATIONS
                                        )
                                    }
                                    prefs.edit()
                                        .putString(KEY_WORKSPACE_MODE, workspaceMode.name)
                                        .putString(KEY_MOUNTED_PATH, mountedPath)
                                        .putString(KEY_PROVIDER_URL, providerUrl)
                                        .putString(KEY_API_KEY, apiKey)
                                        .putString(KEY_MODEL_ID, modelId)
                                        .putString(KEY_PROXY_URL, proxyUrl)
                                        .apply()

                                    val activeWorkspace = if (workspaceMode == WorkspaceMode.FAST_NATIVE) {
                                        nativeWorkspacesDir
                                    } else {
                                        mountedPath.trim()
                                    }
                                    val configJson = JSONObject().apply {
                                        put("workspace_dir", activeWorkspace)
                                        put("workspace_mode", workspaceMode.name.lowercase())
                                        put("bin_dir", File(context.filesDir, "bin").absolutePath)
                                        put("data_dir", context.filesDir.absolutePath)
                                        put("provider_url", providerUrl.trim())
                                        put("api_key", apiKey.trim())
                                        put("model_id", modelId.trim())
                                        put("proxy_url", proxyUrl.trim())
                                    }.toString()
                                    onStartEngine(configJson)
                                }
                            },
                            colors = if (isRunning) {
                                ButtonDefaults.buttonColors(
                                    containerColor = MaterialTheme.colorScheme.error
                                )
                            } else {
                                ButtonDefaults.buttonColors()
                            }
                        ) {
                            Icon(
                                imageVector = if (isRunning) Icons.Default.Stop else Icons.Default.PlayArrow,
                                contentDescription = null,
                                modifier = Modifier.size(18.dp)
                            )
                            Spacer(modifier = Modifier.width(6.dp))
                            Text(if (isRunning) "Stop" else "Start")
                        }
                    }

                    if (!errorMessage.isNullOrBlank()) {
                        Text(
                            text = errorMessage,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error
                        )
                    }

                    if (isRunning && port > 0) {
                        HorizontalDivider()
                        val endpointUrl = "http://127.0.0.1:$port"
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "OpenCode Mobile Endpoint",
                                    style = MaterialTheme.typography.labelMedium
                                )
                                Text(
                                    text = endpointUrl,
                                    style = MaterialTheme.typography.bodySmall,
                                    fontFamily = FontFamily.Monospace
                                )
                                if (password.isNotEmpty()) {
                                    Text(
                                        text = "Basic Auth Password: $password",
                                        style = MaterialTheme.typography.bodySmall,
                                        fontFamily = FontFamily.Monospace
                                    )
                                }
                            }
                            IconButton(
                                onClick = {
                                    val clipText = if (password.isNotEmpty()) {
                                        "URL: $endpointUrl\nPassword: $password"
                                    } else {
                                        endpointUrl
                                    }
                                    copyToClipboard(context, "Agent Engine Credentials", clipText)
                                }
                            ) {
                                Icon(
                                    imageVector = Icons.Default.ContentCopy,
                                    contentDescription = "Copy endpoint and Basic Auth password"
                                )
                            }
                        }
                    }
                }
            }

            // 2. Permissions & Background Execution Onboarding
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text(
                        text = "System Permissions",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Row(
                            modifier = Modifier.weight(1f),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            Icon(
                                imageVector = if (hasStorageAccess) Icons.Default.CheckCircle else Icons.Default.Warning,
                                contentDescription = null,
                                tint = if (hasStorageAccess) {
                                    MaterialTheme.colorScheme.primary
                                } else {
                                    MaterialTheme.colorScheme.error
                                }
                            )
                            Column {
                                Text(
                                    text = "All Files Access",
                                    style = MaterialTheme.typography.bodyMedium,
                                    fontWeight = FontWeight.Medium
                                )
                                Text(
                                    text = if (hasStorageAccess) {
                                        "Granted for /storage/emulated/0"
                                    } else {
                                        "Required to mount shared storage repos"
                                    },
                                    style = MaterialTheme.typography.bodySmall
                                )
                            }
                        }
                        if (!hasStorageAccess && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                            FilledTonalButton(
                                onClick = {
                                    val intent = Intent(
                                        Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                                        Uri.parse("package:${context.packageName}")
                                    )
                                    context.startActivity(intent)
                                }
                            ) {
                                Icon(Icons.Default.Folder, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(4.dp))
                                Text("Grant")
                            }
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Row(
                            modifier = Modifier.weight(1f),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            Icon(
                                imageVector = if (isBatteryExempt) Icons.Default.CheckCircle else Icons.Default.Warning,
                                contentDescription = null,
                                tint = if (isBatteryExempt) {
                                    MaterialTheme.colorScheme.primary
                                } else {
                                    MaterialTheme.colorScheme.tertiary
                                }
                            )
                            Column {
                                Text(
                                    text = "Battery Optimization",
                                    style = MaterialTheme.typography.bodyMedium,
                                    fontWeight = FontWeight.Medium
                                )
                                Text(
                                    text = if (isBatteryExempt) {
                                        "Unrestricted background execution"
                                    } else {
                                        "Exempt :engine service from Doze kills"
                                    },
                                    style = MaterialTheme.typography.bodySmall
                                )
                            }
                        }
                        if (!isBatteryExempt) {
                            OutlinedButton(
                                onClick = {
                                    val intent = Intent(
                                        Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                                        Uri.parse("package:${context.packageName}")
                                    )
                                    context.startActivity(intent)
                                }
                            ) {
                                Icon(
                                    Icons.Default.BatteryChargingFull,
                                    contentDescription = null,
                                    modifier = Modifier.size(16.dp)
                                )
                                Spacer(Modifier.width(4.dp))
                                Text("Exempt")
                            }
                        }
                    }
                }
            }

            // 3. Workspace Storage Mode
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text(
                        text = "Workspace Mode",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )

                    SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                        SegmentedButton(
                            selected = workspaceMode == WorkspaceMode.FAST_NATIVE,
                            onClick = { workspaceMode = WorkspaceMode.FAST_NATIVE },
                            shape = SegmentedButtonDefaults.itemShape(index = 0, count = 2)
                        ) {
                            Text("Fast Native FS")
                        }
                        SegmentedButton(
                            selected = workspaceMode == WorkspaceMode.MOUNTED_STORAGE,
                            onClick = { workspaceMode = WorkspaceMode.MOUNTED_STORAGE },
                            shape = SegmentedButtonDefaults.itemShape(index = 1, count = 2)
                        ) {
                            Text("Mounted Storage")
                        }
                    }

                    if (workspaceMode == WorkspaceMode.FAST_NATIVE) {
                        Text(
                            text = "Path: $nativeWorkspacesDir\nExposed to external editors via DocumentsProvider (dev.agentengine.host.documents).",
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace
                        )
                    } else {
                        OutlinedTextField(
                            value = mountedPath,
                            onValueChange = { mountedPath = it },
                            label = { Text("Mounted Storage Path") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth()
                        )
                    }
                }
            }

            // 4. Provider & Proxy Configuration
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text(
                        text = "Provider & Proxy Configuration",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )

                    OutlinedTextField(
                        value = providerUrl,
                        onValueChange = { providerUrl = it },
                        label = { Text("Provider Base URL") },
                        placeholder = { Text("https://api.openai.com/v1") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth()
                    )

                    OutlinedTextField(
                        value = apiKey,
                        onValueChange = { apiKey = it },
                        label = { Text("API Key (BYOK)") },
                        visualTransformation = PasswordVisualTransformation(),
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth()
                    )

                    OutlinedTextField(
                        value = modelId,
                        onValueChange = { modelId = it },
                        label = { Text("Default Model ID") },
                        placeholder = { Text("gpt-4o / claude-sonnet-4") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth()
                    )

                    OutlinedTextField(
                        value = proxyUrl,
                        onValueChange = { proxyUrl = it },
                        label = { Text("HTTP / SOCKS5 Proxy (Optional)") },
                        placeholder = { Text("socks5://127.0.0.1:1080") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth()
                    )
                }
            }

            Spacer(modifier = Modifier.height(8.dp))
        }
    }
}

private fun checkAllFilesAccess(): Boolean {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        Environment.isExternalStorageManager()
    } else {
        true
    }
}

private fun checkBatteryOptimizationExempt(context: Context): Boolean {
    val pm = context.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return false
    return pm.isIgnoringBatteryOptimizations(context.packageName)
}

private fun copyToClipboard(context: Context, label: String, text: String) {
    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
    clipboard.setPrimaryClip(ClipData.newPlainText(label, text))
    Toast.makeText(context, "Copied to clipboard", Toast.LENGTH_SHORT).show()
}

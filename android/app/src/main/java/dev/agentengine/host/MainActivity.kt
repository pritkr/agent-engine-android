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
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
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
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Dns
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.File

private const val PREFS_NAME = "agent_engine_prefs"
private const val KEY_WORKSPACE_MODE = "workspace_mode"
private const val KEY_MOUNTED_PATH = "mounted_path"
private const val KEY_PROVIDER_URL = "provider_url"
private const val KEY_MODEL_ID = "model_id"
private const val KEY_PROXY_URL = "proxy_url"

enum class WorkspaceMode {
    FAST_NATIVE,
    MOUNTED_STORAGE
}

enum class HostTab(val label: String) {
    HOST("Host"),
    TOOLS("Tools")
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
    val secretStore = remember { EncryptedSecretStore(prefs) }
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
        mutableStateOf(secretStore.loadApiKey())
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

    val activeWorkspace = if (workspaceMode == WorkspaceMode.FAST_NATIVE) {
        nativeWorkspacesDir
    } else {
        mountedPath.trim()
    }

    var selectedTab by remember { mutableStateOf(HostTab.HOST) }
    var workspaces by remember { mutableStateOf<List<WorkspaceInfo>>(emptyList()) }

    val client = remember(isRunning, port, password) {
        if (isRunning && port > 0) EngineHttpClient(port, password) else null
    }

    val scope = rememberCoroutineScope()

    LaunchedEffect(client) {
        if (client != null) {
            client.listWorkspaces().onSuccess { workspaces = it }
        } else {
            workspaces = emptyList()
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Agent Engine Host") }
            )
        },
        bottomBar = {
            NavigationBar {
                NavigationBarItem(
                    selected = selectedTab == HostTab.HOST,
                    onClick = { selectedTab = HostTab.HOST },
                    icon = { Icon(Icons.Default.Dns, contentDescription = "Host") },
                    label = { Text(HostTab.HOST.label) }
                )
                NavigationBarItem(
                    selected = selectedTab == HostTab.TOOLS,
                    onClick = { selectedTab = HostTab.TOOLS },
                    icon = { Icon(Icons.Default.Build, contentDescription = "Tools") },
                    label = { Text(HostTab.TOOLS.label) }
                )
            }
        }
    ) { innerPadding ->
        when (selectedTab) {
            HostTab.HOST -> HostTabContent(
                modifier = Modifier.padding(innerPadding),
                isRunning = isRunning,
                port = port,
                password = password,
                errorMessage = errorMessage,
                hasStorageAccess = hasStorageAccess,
                isBatteryExempt = isBatteryExempt,
                workspaceMode = workspaceMode,
                onWorkspaceModeChange = { workspaceMode = it },
                nativeWorkspacesDir = nativeWorkspacesDir,
                mountedPath = mountedPath,
                onMountedPathChange = { mountedPath = it },
                workspaces = workspaces,
                onRefreshWorkspaces = {
                    scope.launch {
                        client?.listWorkspaces()?.onSuccess { workspaces = it }
                    }
                },
                providerUrl = providerUrl,
                onProviderUrlChange = { providerUrl = it },
                apiKey = apiKey,
                onApiKeyChange = { apiKey = it },
                modelId = modelId,
                onModelIdChange = { modelId = it },
                proxyUrl = proxyUrl,
                onProxyUrlChange = { proxyUrl = it },
                client = client,
                onStartEngine = {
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
                        .putString(KEY_MODEL_ID, modelId)
                        .putString(KEY_PROXY_URL, proxyUrl)
                        .apply()
                    secretStore.saveApiKey(apiKey)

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
                },
                onStopEngine = onStopEngine,
                onSaveProviderPrefs = {
                    prefs.edit()
                        .putString(KEY_PROVIDER_URL, providerUrl)
                        .putString(KEY_MODEL_ID, modelId)
                        .putString(KEY_PROXY_URL, proxyUrl)
                        .apply()
                    secretStore.saveApiKey(apiKey)
                }
            )

            HostTab.TOOLS -> ToolsTabContent(
                modifier = Modifier.padding(innerPadding),
                isRunning = isRunning,
                port = port,
                activeWorkspace = activeWorkspace,
                workspaces = workspaces,
                client = client
            )
        }
    }
}

@Composable
private fun HostTabContent(
    modifier: Modifier = Modifier,
    isRunning: Boolean,
    port: Int,
    password: String,
    errorMessage: String?,
    hasStorageAccess: Boolean,
    isBatteryExempt: Boolean,
    workspaceMode: WorkspaceMode,
    onWorkspaceModeChange: (WorkspaceMode) -> Unit,
    nativeWorkspacesDir: String,
    mountedPath: String,
    onMountedPathChange: (String) -> Unit,
    workspaces: List<WorkspaceInfo>,
    onRefreshWorkspaces: () -> Unit,
    providerUrl: String,
    onProviderUrlChange: (String) -> Unit,
    apiKey: String,
    onApiKeyChange: (String) -> Unit,
    modelId: String,
    onModelIdChange: (String) -> Unit,
    proxyUrl: String,
    onProxyUrlChange: (String) -> Unit,
    client: EngineHttpClient?,
    onStartEngine: () -> Unit,
    onStopEngine: () -> Unit,
    onSaveProviderPrefs: () -> Unit
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var isApplyingProvider by remember { mutableStateOf(false) }
    var providerApplyStatus by remember { mutableStateOf<String?>(null) }
    var providerApplyError by remember { mutableStateOf(false) }

    Column(
        modifier = modifier
            .fillMaxSize()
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
                            if (isRunning) onStopEngine() else onStartEngine()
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
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = "Workspace Mode",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    if (client != null) {
                        IconButton(onClick = onRefreshWorkspaces) {
                            Icon(
                                imageVector = Icons.Default.Refresh,
                                contentDescription = "Refresh workspaces"
                            )
                        }
                    }
                }

                SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                    SegmentedButton(
                        selected = workspaceMode == WorkspaceMode.FAST_NATIVE,
                        onClick = { onWorkspaceModeChange(WorkspaceMode.FAST_NATIVE) },
                        shape = SegmentedButtonDefaults.itemShape(index = 0, count = 2)
                    ) {
                        Text("Fast Native FS")
                    }
                    SegmentedButton(
                        selected = workspaceMode == WorkspaceMode.MOUNTED_STORAGE,
                        onClick = { onWorkspaceModeChange(WorkspaceMode.MOUNTED_STORAGE) },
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
                        onValueChange = onMountedPathChange,
                        label = { Text("Mounted Storage Path") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth()
                    )
                }

                if (workspaces.isNotEmpty()) {
                    Text(
                        text = "Discovered Workspaces",
                        style = MaterialTheme.typography.labelMedium
                    )
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        workspaces.forEach { ws ->
                            AssistChip(
                                onClick = {
                                    onWorkspaceModeChange(WorkspaceMode.MOUNTED_STORAGE)
                                    onMountedPathChange(ws.path)
                                },
                                label = { Text(ws.name, maxLines = 1, overflow = TextOverflow.Ellipsis) }
                            )
                        }
                    }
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
                    onValueChange = onProviderUrlChange,
                    label = { Text("Provider Base URL") },
                    placeholder = { Text("https://api.openai.com/v1") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                OutlinedTextField(
                    value = apiKey,
                    onValueChange = onApiKeyChange,
                    label = { Text("API Key (BYOK)") },
                    visualTransformation = PasswordVisualTransformation(),
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                OutlinedTextField(
                    value = modelId,
                    onValueChange = onModelIdChange,
                    label = { Text("Default Model ID") },
                    placeholder = { Text("gpt-4o / claude-sonnet-4") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                OutlinedTextField(
                    value = proxyUrl,
                    onValueChange = onProxyUrlChange,
                    label = { Text("HTTP / SOCKS5 Proxy (Optional)") },
                    placeholder = { Text("socks5://127.0.0.1:1080") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                FilledTonalButton(
                    onClick = {
                        val activeClient = client ?: return@FilledTonalButton
                        onSaveProviderPrefs()
                        isApplyingProvider = true
                        providerApplyStatus = null
                        providerApplyError = false
                        scope.launch {
                            activeClient.updateProvider(
                                baseUrl = providerUrl.trim(),
                                apiKey = apiKey.trim(),
                                proxyUrl = proxyUrl.trim()
                            ).onSuccess {
                                providerApplyError = false
                                providerApplyStatus = "Applied live configuration to running engine"
                            }.onFailure { err ->
                                providerApplyError = true
                                providerApplyStatus = err.message ?: "Failed to update provider"
                            }
                            isApplyingProvider = false
                        }
                    },
                    enabled = client != null && !isApplyingProvider,
                    modifier = Modifier.fillMaxWidth()
                ) {
                    if (isApplyingProvider) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            strokeWidth = 2.dp
                        )
                        Spacer(Modifier.width(8.dp))
                    }
                    Text("Apply to Running Engine")
                }

                if (!providerApplyStatus.isNullOrBlank()) {
                    Text(
                        text = providerApplyStatus!!,
                        style = MaterialTheme.typography.bodySmall,
                        color = if (providerApplyError) {
                            MaterialTheme.colorScheme.error
                        } else {
                            MaterialTheme.colorScheme.primary
                        }
                    )
                }
            }
        }

        Spacer(modifier = Modifier.height(8.dp))
    }
}

@Composable
private fun ToolsTabContent(
    modifier: Modifier = Modifier,
    isRunning: Boolean,
    port: Int,
    activeWorkspace: String,
    workspaces: List<WorkspaceInfo>,
    client: EngineHttpClient?
) {
    val scope = rememberCoroutineScope()

    var health by remember { mutableStateOf<EngineHealth?>(null) }
    var healthError by remember { mutableStateOf<String?>(null) }
    var isLoadingHealth by remember { mutableStateOf(false) }

    var harnessList by remember { mutableStateOf<HarnessListResult?>(null) }
    var harnessError by remember { mutableStateOf<String?>(null) }
    var isSwitchingHarness by remember { mutableStateOf(false) }

    var repoPath by remember(activeWorkspace) { mutableStateOf(activeWorkspace) }
    var gitStatus by remember { mutableStateOf<GitStatusResult?>(null) }
    var gitDiff by remember { mutableStateOf<GitDiffResult?>(null) }
    var gitError by remember { mutableStateOf<String?>(null) }
    var isLoadingGit by remember { mutableStateOf(false) }
    var showingDiff by remember { mutableStateOf(false) }

    var searchRoot by remember(activeWorkspace) { mutableStateOf(activeWorkspace) }
    var searchPattern by remember { mutableStateOf("") }
    var searchResult by remember { mutableStateOf<SearchResult?>(null) }
    var searchError by remember { mutableStateOf<String?>(null) }
    var isSearching by remember { mutableStateOf(false) }

    var binaries by remember { mutableStateOf<List<BinaryInfo>>(emptyList()) }
    var binariesError by remember { mutableStateOf<String?>(null) }
    var isLoadingBinaries by remember { mutableStateOf(false) }
    var binaryName by remember { mutableStateOf("") }
    var binaryUrl by remember { mutableStateOf("") }
    var binarySha256 by remember { mutableStateOf("") }
    var isInstallingBinary by remember { mutableStateOf(false) }
    var installBinaryMessage by remember { mutableStateOf<String?>(null) }

    fun refreshBinaries() {
        val activeClient = client ?: return
        isLoadingBinaries = true
        binariesError = null
        scope.launch {
            activeClient.listBinaries()
                .onSuccess { binaries = it }
                .onFailure { binariesError = it.message ?: "Failed to load binaries" }
            isLoadingBinaries = false
        }
    }

    fun refreshHealth() {
        val activeClient = client ?: return
        isLoadingHealth = true
        healthError = null
        harnessError = null
        scope.launch {
            activeClient.fetchHealth()
                .onSuccess { health = it }
                .onFailure { healthError = it.message ?: "Health check failed" }
            activeClient.fetchHarnesses()
                .onSuccess { harnessList = it }
                .onFailure { harnessError = it.message }
            isLoadingHealth = false
        }
    }

    fun onSwitchHarness(name: String) {
        val activeClient = client ?: return
        isSwitchingHarness = true
        harnessError = null
        scope.launch {
            activeClient.switchHarness(name)
                .onSuccess { refreshHealth() }
                .onFailure { harnessError = it.message ?: "Failed to switch harness" }
            isSwitchingHarness = false
        }
    }

    LaunchedEffect(client) {
        if (client != null) {
            refreshHealth()
            refreshBinaries()
        } else {
            health = null
            healthError = null
            harnessList = null
            harnessError = null
            binaries = emptyList()
            binariesError = null
            installBinaryMessage = null
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        if (!isRunning || port <= 0 || client == null) {
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.surfaceVariant
                )
            ) {
                Row(
                    modifier = Modifier.padding(16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Icon(
                        imageVector = Icons.Default.Warning,
                        contentDescription = null,
                        tint = MaterialTheme.colorScheme.tertiary
                    )
                    Text(
                        text = "Start the engine on the Host tab to inspect health, run Git Status/Diff, or search code.",
                        style = MaterialTheme.typography.bodyMedium
                    )
                }
            }
        }

        // 1. Engine Health / Harnesses Card
        Card(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = "Engine Health & Harnesses",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    IconButton(
                        onClick = { refreshHealth() },
                        enabled = client != null && !isLoadingHealth
                    ) {
                        if (isLoadingHealth) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(18.dp),
                                strokeWidth = 2.dp
                            )
                        } else {
                            Icon(Icons.Default.Refresh, contentDescription = "Refresh health")
                        }
                    }
                }

                if (healthError != null) {
                    Text(
                        text = healthError!!,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error
                    )
                } else if (health != null) {
                    val h = health!!
                    Text(
                        text = "Gateway: ${h.status} (127.0.0.1:${h.port})",
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace
                    )
                    Text(
                        text = "Harness Driver: ${h.driver} • State: ${h.harnessState}",
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace
                    )
                    if (h.harnessPort != null || h.harnessPid != null) {
                        Text(
                            text = buildString {
                                h.harnessPort?.let { append("Harness Port: $it  ") }
                                h.harnessPid?.let { append("PID: $it") }
                            },
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace
                        )
                    }
                } else if (client != null) {
                    Text(
                        text = "Tap refresh to query /health",
                        style = MaterialTheme.typography.bodySmall
                    )
                }

                if (client != null) {
                    val registeredHarnesses = harnessList?.harnesses?.takeIf { it.isNotEmpty() }
                        ?: listOf("in-process-stub", "ocd", "acp")
                    val activeHarness = harnessList?.active?.takeIf { it.isNotBlank() } ?: health?.driver

                    HorizontalDivider(modifier = Modifier.padding(vertical = 4.dp))
                    Text(
                        text = "Registered Harnesses",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        registeredHarnesses.forEach { harnessName ->
                            val isSelected = harnessName == activeHarness
                            FilterChip(
                                selected = isSelected,
                                onClick = { if (!isSelected) onSwitchHarness(harnessName) },
                                enabled = !isSwitchingHarness && !isLoadingHealth,
                                label = { Text(harnessName) }
                            )
                        }
                    }
                    if (isSwitchingHarness) {
                        Text(
                            text = "Switching harness…",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                    if (harnessError != null) {
                        Text(
                            text = harnessError!!,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error
                        )
                    }
                }
            }
        }

        // 2. Git Status / Diff Viewer Card
        Card(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Icon(Icons.Default.Code, contentDescription = null)
                    Text(
                        text = "Git Status & Diff",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                }

                OutlinedTextField(
                    value = repoPath,
                    onValueChange = { repoPath = it },
                    label = { Text("Repository Path") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                if (workspaces.isNotEmpty()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        workspaces.forEach { ws ->
                            AssistChip(
                                onClick = { repoPath = ws.path },
                                label = { Text(ws.name, maxLines = 1, overflow = TextOverflow.Ellipsis) }
                            )
                        }
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    FilledTonalButton(
                        onClick = {
                            val activeClient = client ?: return@FilledTonalButton
                            isLoadingGit = true
                            gitError = null
                            showingDiff = false
                            scope.launch {
                                activeClient.gitStatus(repoPath.trim())
                                    .onSuccess { gitStatus = it }
                                    .onFailure { gitError = it.message ?: "git status failed" }
                                isLoadingGit = false
                            }
                        },
                        enabled = client != null && !isLoadingGit && repoPath.isNotBlank(),
                        modifier = Modifier.weight(1f)
                    ) {
                        Text("Git Status")
                    }

                    OutlinedButton(
                        onClick = {
                            val activeClient = client ?: return@OutlinedButton
                            isLoadingGit = true
                            gitError = null
                            showingDiff = true
                            scope.launch {
                                activeClient.gitDiff(repoPath.trim())
                                    .onSuccess { gitDiff = it }
                                    .onFailure { gitError = it.message ?: "git diff failed" }
                                isLoadingGit = false
                            }
                        },
                        enabled = client != null && !isLoadingGit && repoPath.isNotBlank(),
                        modifier = Modifier.weight(1f)
                    ) {
                        Text("Git Diff")
                    }
                }

                if (isLoadingGit) {
                    Box(modifier = Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator(modifier = Modifier.size(24.dp))
                    }
                }

                if (gitError != null) {
                    Text(
                        text = gitError!!,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error
                    )
                }

                if (!showingDiff && gitStatus != null) {
                    val status = gitStatus!!
                    if (status.branch.isNotBlank()) {
                        Text(
                            text = "Branch: ${status.branch}",
                            style = MaterialTheme.typography.labelLarge,
                            fontFamily = FontFamily.Monospace
                        )
                    }
                    if (status.entries.isNotEmpty()) {
                        status.entries.forEach { entry ->
                            Surface(
                                color = MaterialTheme.colorScheme.surfaceVariant,
                                shape = MaterialTheme.shapes.small,
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Text(
                                        text = entry.path,
                                        style = MaterialTheme.typography.bodySmall,
                                        fontFamily = FontFamily.Monospace,
                                        modifier = Modifier.weight(1f)
                                    )
                                    Spacer(Modifier.width(8.dp))
                                    Text(
                                        text = if (entry.staged) "${entry.kind} (staged)" else entry.kind,
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.primary
                                    )
                                }
                            }
                        }
                    } else {
                        Text(
                            text = status.rawJson,
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace
                        )
                    }
                }

                if (showingDiff && gitDiff != null) {
                    val diff = gitDiff!!
                    if (diff.entries.isNotEmpty()) {
                        diff.entries.forEach { entry ->
                            Surface(
                                color = MaterialTheme.colorScheme.surfaceVariant,
                                shape = MaterialTheme.shapes.small,
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Column(
                                    modifier = Modifier.padding(10.dp),
                                    verticalArrangement = Arrangement.spacedBy(4.dp)
                                ) {
                                    Text(
                                        text = "${entry.kind.uppercase()}: ${entry.path}",
                                        style = MaterialTheme.typography.labelMedium,
                                        fontFamily = FontFamily.Monospace,
                                        fontWeight = FontWeight.SemiBold
                                    )
                                    if (entry.patch.isNotBlank()) {
                                        Text(
                                            text = entry.patch,
                                            style = MaterialTheme.typography.bodySmall,
                                            fontFamily = FontFamily.Monospace,
                                            modifier = Modifier.horizontalScroll(rememberScrollState())
                                        )
                                    }
                                }
                            }
                        }
                    } else {
                        Text(
                            text = diff.rawJson,
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace
                        )
                    }
                }
            }
        }

        // 3. Code Search (ripgrep) Card
        Card(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Icon(Icons.Default.Search, contentDescription = null)
                    Text(
                        text = "Code Search (ripgrep)",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                }

                OutlinedTextField(
                    value = searchRoot,
                    onValueChange = { searchRoot = it },
                    label = { Text("Search Root") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                OutlinedTextField(
                    value = searchPattern,
                    onValueChange = { searchPattern = it },
                    label = { Text("Regex Pattern") },
                    placeholder = { Text("fn main|TODO|EngineHttpClient") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                Button(
                    onClick = {
                        val activeClient = client ?: return@Button
                        isSearching = true
                        searchError = null
                        scope.launch {
                            activeClient.search(
                                root = searchRoot.trim(),
                                pattern = searchPattern
                            ).onSuccess {
                                searchResult = it
                            }.onFailure {
                                searchError = it.message ?: "Search failed"
                            }
                            isSearching = false
                        }
                    },
                    enabled = client != null && !isSearching && searchRoot.isNotBlank() && searchPattern.isNotBlank(),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    if (isSearching) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            strokeWidth = 2.dp
                        )
                        Spacer(Modifier.width(8.dp))
                    }
                    Text("Search")
                }

                if (searchError != null) {
                    Text(
                        text = searchError!!,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error
                    )
                }

                if (searchResult != null) {
                    val result = searchResult!!
                    if (result.matches.isNotEmpty()) {
                        Text(
                            text = "${result.matches.size} match(es)",
                            style = MaterialTheme.typography.labelMedium
                        )
                        result.matches.forEach { m ->
                            Surface(
                                color = MaterialTheme.colorScheme.surfaceVariant,
                                shape = MaterialTheme.shapes.small,
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Column(modifier = Modifier.padding(8.dp)) {
                                    Text(
                                        text = "${m.path}:${m.lineNumber}",
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = MaterialTheme.colorScheme.primary
                                    )
                                    Text(
                                        text = m.lineText.trimEnd(),
                                        style = MaterialTheme.typography.bodySmall,
                                        fontFamily = FontFamily.Monospace
                                    )
                                }
                            }
                        }
                    } else {
                        Text(
                            text = result.rawJson,
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace
                        )
                    }
                }
            }
        }

        // 4. Sidecar Binaries ($filesDir/bin) Card
        Card(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = "Sidecar Binaries (\$filesDir/bin)",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    IconButton(
                        onClick = { refreshBinaries() },
                        enabled = client != null && !isLoadingBinaries
                    ) {
                        if (isLoadingBinaries) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(18.dp),
                                strokeWidth = 2.dp
                            )
                        } else {
                            Icon(Icons.Default.Refresh, contentDescription = "Refresh binaries")
                        }
                    }
                }

                if (binariesError != null) {
                    Text(
                        text = binariesError!!,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error
                    )
                }

                if (binaries.isEmpty() && !isLoadingBinaries && binariesError == null) {
                    Text(
                        text = if (client == null) {
                            "Start engine to inspect installed binaries."
                        } else {
                            "No sidecar binaries installed."
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                } else {
                    binaries.forEach { bin ->
                        Surface(
                            color = MaterialTheme.colorScheme.surfaceVariant,
                            shape = MaterialTheme.shapes.small,
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Column(modifier = Modifier.padding(8.dp)) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Text(
                                        text = bin.name,
                                        style = MaterialTheme.typography.labelMedium,
                                        fontWeight = FontWeight.SemiBold,
                                        fontFamily = FontFamily.Monospace
                                    )
                                    Text(
                                        text = "${formatBytes(bin.sizeBytes)} • ${if (bin.executable) "exec" else "non-exec"}",
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = if (bin.executable) {
                                            MaterialTheme.colorScheme.primary
                                        } else {
                                            MaterialTheme.colorScheme.onSurfaceVariant
                                        }
                                    )
                                }
                                if (bin.path.isNotBlank()) {
                                    Text(
                                        text = bin.path,
                                        style = MaterialTheme.typography.bodySmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis
                                    )
                                }
                            }
                        }
                    }
                }

                HorizontalDivider()

                OutlinedTextField(
                    value = binaryName,
                    onValueChange = { binaryName = it },
                    label = { Text("Name") },
                    placeholder = { Text("rg") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )
                OutlinedTextField(
                    value = binaryUrl,
                    onValueChange = { binaryUrl = it },
                    label = { Text("URL") },
                    placeholder = { Text("https://...") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )
                OutlinedTextField(
                    value = binarySha256,
                    onValueChange = { binarySha256 = it },
                    label = { Text("SHA-256 (optional)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth()
                )

                Button(
                    onClick = {
                        val activeClient = client ?: return@Button
                        val trimmedName = binaryName.trim()
                        val trimmedUrl = binaryUrl.trim()
                        val trimmedSha = binarySha256.trim().ifBlank { null }
                        isInstallingBinary = true
                        binariesError = null
                        installBinaryMessage = null
                        scope.launch {
                            activeClient.installBinary(
                                name = trimmedName,
                                url = trimmedUrl,
                                sha256 = trimmedSha
                            ).onSuccess {
                                installBinaryMessage = "Installed $trimmedName"
                                binaryName = ""
                                binaryUrl = ""
                                binarySha256 = ""
                                refreshBinaries()
                            }.onFailure {
                                binariesError = it.message ?: "Failed to install binary"
                            }
                            isInstallingBinary = false
                        }
                    },
                    enabled = client != null && !isInstallingBinary && binaryName.isNotBlank() && binaryUrl.isNotBlank(),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    if (isInstallingBinary) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            strokeWidth = 2.dp
                        )
                        Spacer(Modifier.width(8.dp))
                    }
                    Text("Install Binary")
                }

                if (installBinaryMessage != null) {
                    Text(
                        text = installBinaryMessage!!,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.primary
                    )
                }
            }
        }

        Spacer(modifier = Modifier.height(8.dp))
    }
}

private fun formatBytes(bytes: Long): String {
    return when {
        bytes < 1024L -> "$bytes B"
        bytes < 1024L * 1024L -> "${bytes / 1024L} KB"
        else -> String.format("%.1f MB", bytes / (1024.0 * 1024.0))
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

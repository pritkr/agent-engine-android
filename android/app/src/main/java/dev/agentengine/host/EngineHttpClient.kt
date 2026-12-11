package dev.agentengine.host

import android.util.Base64
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL

data class EngineHealth(
    val status: String,
    val port: Int,
    val driver: String,
    val harnessState: String,
    val harnessPort: Int?,
    val harnessPid: Long?,
    val rawJson: String
)

data class GitStatusEntry(
    val path: String,
    val kind: String,
    val staged: Boolean
)

data class GitStatusResult(
    val branch: String,
    val entries: List<GitStatusEntry>,
    val rawJson: String
)

data class GitDiffEntry(
    val path: String,
    val kind: String,
    val staged: Boolean,
    val patch: String
)

data class GitDiffResult(
    val entries: List<GitDiffEntry>,
    val rawJson: String
)

data class SearchMatch(
    val path: String,
    val lineNumber: Long,
    val lineText: String
)

data class SearchResult(
    val matches: List<SearchMatch>,
    val rawJson: String
)

data class WorkspaceInfo(
    val name: String,
    val path: String
)

data class HarnessListResult(
    val active: String,
    val harnesses: List<String>,
    val rawJson: String
)

data class BinaryInfo(
    val name: String,
    val path: String,
    val sizeBytes: Long,
    val executable: Boolean
)

class EngineHttpClient(
    private val port: Int,
    private val password: String
) {
    private val baseUrl: String
        get() = "http://127.0.0.1:$port"

    suspend fun fetchHealth(): Result<EngineHealth> = withContext(Dispatchers.IO) {
        runCatching {
            val body = request("GET", "/health")
            val json = JSONObject(body)
            val harnessObj = json.optJSONObject("harness")
            val harnessState = harnessObj?.optString("state", "unknown") ?: "unknown"
            val harnessPort = harnessObj?.takeIf { it.has("port") && !it.isNull("port") }
                ?.optInt("port")
            val harnessPid = harnessObj?.takeIf { it.has("pid") && !it.isNull("pid") }
                ?.optLong("pid")

            EngineHealth(
                status = json.optString("status", "unknown"),
                port = json.optInt("port", port),
                driver = json.optString("driver", "unknown"),
                harnessState = harnessState,
                harnessPort = harnessPort,
                harnessPid = harnessPid,
                rawJson = body
            )
        }
    }

    suspend fun gitStatus(repoPath: String): Result<GitStatusResult> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("repo_path", repoPath)
            }.toString()
            val body = request("POST", "/local/git/status", payload)
            val json = JSONObject(body)
            val dataObj = json.optJSONObject("data") ?: json.optJSONObject("result") ?: json
            val branch = dataObj.optString("branch", "")
            val entriesArray = dataObj.optJSONArray("entries") ?: JSONArray()
            val entries = buildList {
                for (i in 0 until entriesArray.length()) {
                    val item = entriesArray.optJSONObject(i) ?: continue
                    add(
                        GitStatusEntry(
                            path = item.optString("path", ""),
                            kind = item.optString("kind", "unknown"),
                            staged = item.optBoolean("staged", false)
                        )
                    )
                }
            }
            GitStatusResult(
                branch = branch,
                entries = entries,
                rawJson = body
            )
        }
    }

    suspend fun gitDiff(repoPath: String): Result<GitDiffResult> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("repo_path", repoPath)
            }.toString()
            val body = request("POST", "/local/git/diff", payload)
            val trimmed = body.trim()
            val entriesArray: JSONArray = if (trimmed.startsWith("[")) {
                JSONArray(trimmed)
            } else {
                val json = JSONObject(trimmed)
                val dataObj = json.optJSONObject("data") ?: json.optJSONObject("result") ?: json
                dataObj.optJSONArray("diffs")
                    ?: dataObj.optJSONArray("entries")
                    ?: dataObj.optJSONArray("files")
                    ?: JSONArray()
            }
            val entries = buildList {
                for (i in 0 until entriesArray.length()) {
                    val item = entriesArray.optJSONObject(i) ?: continue
                    add(
                        GitDiffEntry(
                            path = item.optString("path", ""),
                            kind = item.optString("kind", "modified"),
                            staged = item.optBoolean("staged", false),
                            patch = item.optString("patch", "")
                        )
                    )
                }
            }
            GitDiffResult(
                entries = entries,
                rawJson = body
            )
        }
    }

    suspend fun search(
        root: String,
        pattern: String,
        maxResults: Int = 50
    ): Result<SearchResult> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("root", root)
                put("pattern", pattern)
                put("max_results", maxResults)
            }.toString()
            val body = request("POST", "/local/search", payload)
            val trimmed = body.trim()
            val matchesArray: JSONArray = if (trimmed.startsWith("[")) {
                JSONArray(trimmed)
            } else {
                val json = JSONObject(trimmed)
                val dataObj = json.optJSONObject("data") ?: json.optJSONObject("result") ?: json
                dataObj.optJSONArray("matches")
                    ?: dataObj.optJSONArray("results")
                    ?: JSONArray()
            }
            val matches = buildList {
                for (i in 0 until matchesArray.length()) {
                    val item = matchesArray.optJSONObject(i) ?: continue
                    add(
                        SearchMatch(
                            path = item.optString("path", ""),
                            lineNumber = item.optLong("line_number", 0L),
                            lineText = item.optString("line_text", "")
                        )
                    )
                }
            }
            SearchResult(
                matches = matches,
                rawJson = body
            )
        }
    }

    suspend fun updateProvider(
        baseUrl: String,
        apiKey: String,
        proxyUrl: String
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("provider_url", baseUrl)
                put("api_key", apiKey)
                put("proxy_url", proxyUrl)
            }.toString()
            request("POST", "/local/provider", payload)
        }
    }

    suspend fun listWorkspaces(): Result<List<WorkspaceInfo>> = withContext(Dispatchers.IO) {
        runCatching {
            val body = request("GET", "/local/workspaces")
            val trimmed = body.trim()
            val array: JSONArray = if (trimmed.startsWith("[")) {
                JSONArray(trimmed)
            } else {
                val json = JSONObject(trimmed)
                json.optJSONArray("workspaces") ?: JSONArray()
            }
            buildList {
                for (i in 0 until array.length()) {
                    when (val item = array.opt(i)) {
                        is JSONObject -> add(
                            WorkspaceInfo(
                                name = item.optString("name", item.optString("path", "")),
                                path = item.optString("path", "")
                            )
                        )
                        is String -> add(
                            WorkspaceInfo(
                                name = item.substringAfterLast('/').ifEmpty { item },
                                path = item
                            )
                        )
                    }
                }
            }
        }
    }

    suspend fun fetchHarnesses(): Result<HarnessListResult> = withContext(Dispatchers.IO) {
        runCatching {
            val body = request("GET", "/local/harnesses")
            val trimmed = body.trim()
            if (trimmed.startsWith("[")) {
                val array = JSONArray(trimmed)
                HarnessListResult(
                    active = "",
                    harnesses = parseHarnessNames(array),
                    rawJson = body
                )
            } else {
                val json = JSONObject(trimmed)
                val dataObj = json.optJSONObject("data") ?: json.optJSONObject("result") ?: json
                val active = dataObj.optString("active", "")
                    .ifBlank { dataObj.optString("active_harness", "") }
                val array = dataObj.optJSONArray("harnesses")
                    ?: dataObj.optJSONArray("available")
                    ?: dataObj.optJSONArray("registered")
                    ?: JSONArray()
                HarnessListResult(
                    active = active,
                    harnesses = parseHarnessNames(array),
                    rawJson = body
                )
            }
        }
    }

    suspend fun switchHarness(name: String): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("name", name)
            }.toString()
            request("POST", "/local/harnesses/active", payload)
            Unit
        }
    }

    suspend fun listBinaries(): Result<List<BinaryInfo>> = withContext(Dispatchers.IO) {
        runCatching {
            val body = request("GET", "/local/binaries")
            val trimmed = body.trim()
            val array: JSONArray = if (trimmed.startsWith("[")) {
                JSONArray(trimmed)
            } else {
                val json = JSONObject(trimmed)
                val dataObj = json.optJSONObject("data") ?: json.optJSONObject("result") ?: json
                dataObj.optJSONArray("binaries") ?: JSONArray()
            }
            buildList {
                for (i in 0 until array.length()) {
                    val item = array.optJSONObject(i) ?: continue
                    val name = item.optString("name", "")
                    val path = item.optString("path", "")
                    val sizeBytes = when {
                        item.has("size_bytes") -> item.optLong("size_bytes", 0L)
                        item.has("sizeBytes") -> item.optLong("sizeBytes", 0L)
                        else -> item.optLong("size", 0L)
                    }
                    val executable = item.optBoolean("executable", false)
                    if (name.isNotBlank() || path.isNotBlank()) {
                        add(
                            BinaryInfo(
                                name = name.ifBlank { path.substringAfterLast('/') },
                                path = path,
                                sizeBytes = sizeBytes,
                                executable = executable
                            )
                        )
                    }
                }
            }
        }
    }

    suspend fun installBinary(
        name: String,
        url: String,
        sha256: String?
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("name", name)
                put("url", url)
                if (!sha256.isNullOrBlank()) {
                    put("sha256", sha256.trim())
                }
            }.toString()
            request("POST", "/local/binaries/install", payload)
            Unit
        }
    }

    private fun parseHarnessNames(array: JSONArray): List<String> = buildList {
        for (i in 0 until array.length()) {
            when (val item = array.opt(i)) {
                is String -> if (item.isNotBlank()) add(item)
                is JSONObject -> {
                    val name = item.optString("name", "")
                        .ifBlank { item.optString("id", "") }
                    if (name.isNotBlank()) add(name)
                }
            }
        }
    }

    private fun request(method: String, path: String, jsonBody: String? = null): String {
        if (port <= 0) {
            throw IOException("Engine is not listening on a valid port")
        }
        val url = URL("$baseUrl$path")
        val conn = (url.openConnection() as HttpURLConnection).apply {
            requestMethod = method
            connectTimeout = 5_000
            readTimeout = 15_000
            useCaches = false
            setRequestProperty("Accept", "application/json")
            if (password.isNotEmpty()) {
                val rawCreds = "opencode:$password".toByteArray(Charsets.UTF_8)
                val encoded = Base64.encodeToString(rawCreds, Base64.NO_WRAP)
                setRequestProperty("Authorization", "Basic $encoded")
            }
            if (jsonBody != null) {
                doOutput = true
                setRequestProperty("Content-Type", "application/json; charset=utf-8")
            }
        }

        try {
            if (jsonBody != null) {
                conn.outputStream.use { os ->
                    os.write(jsonBody.toByteArray(Charsets.UTF_8))
                }
            }
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else conn.errorStream
            val responseText = stream?.bufferedReader(Charsets.UTF_8)?.use { it.readText() } ?: ""
            if (code !in 200..299) {
                throw IOException("HTTP $code: ${responseText.ifBlank { conn.responseMessage ?: "Request failed" }}")
            }
            return responseText
        } finally {
            conn.disconnect()
        }
    }
}

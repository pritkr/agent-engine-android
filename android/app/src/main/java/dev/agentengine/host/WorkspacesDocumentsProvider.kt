package dev.agentengine.host

import android.database.Cursor
import android.database.MatrixCursor
import android.os.CancellationSignal
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract.Document
import android.provider.DocumentsContract.Root
import android.provider.DocumentsProvider
import android.webkit.MimeTypeMap
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException

private const val WORKSPACES_ROOT_DOC_ID = "workspaces"

/**
 * Resolves [docId] safely under [root], returning `null` if [docId] has an invalid
 * prefix or escapes [root] via path traversal (`..`).
 */
internal fun resolveSafeWorkspacePath(root: File, docId: String): File? {
    val rootCanonical = root.canonicalFile
    if (docId == WORKSPACES_ROOT_DOC_ID) {
        return rootCanonical
    }
    if (!docId.startsWith("$WORKSPACES_ROOT_DOC_ID/")) {
        return null
    }
    val relative = docId.removePrefix("$WORKSPACES_ROOT_DOC_ID/")
    if (relative.isEmpty()) {
        return null
    }
    val resolved = File(rootCanonical, relative).canonicalFile
    if (resolved.path != rootCanonical.path &&
        !resolved.path.startsWith(rootCanonical.path + File.separator)
    ) {
        return null
    }
    return resolved
}

class WorkspacesDocumentsProvider : DocumentsProvider() {

    companion object {
        private const val ROOT_ID = "workspaces_root"
        private const val ROOT_DOC_ID = "workspaces"

        private val DEFAULT_ROOT_PROJECTION = arrayOf(
            Root.COLUMN_ROOT_ID,
            Root.COLUMN_MIME_TYPES,
            Root.COLUMN_FLAGS,
            Root.COLUMN_ICON,
            Root.COLUMN_TITLE,
            Root.COLUMN_SUMMARY,
            Root.COLUMN_DOCUMENT_ID,
            Root.COLUMN_AVAILABLE_BYTES
        )

        private val DEFAULT_DOCUMENT_PROJECTION = arrayOf(
            Document.COLUMN_DOCUMENT_ID,
            Document.COLUMN_MIME_TYPE,
            Document.COLUMN_DISPLAY_NAME,
            Document.COLUMN_LAST_MODIFIED,
            Document.COLUMN_FLAGS,
            Document.COLUMN_SIZE
        )
    }

    private lateinit var workspacesDir: File

    override fun onCreate(): Boolean {
        val ctx = context ?: return false
        workspacesDir = File(ctx.filesDir, "workspaces").apply {
            if (!exists()) mkdirs()
        }
        return true
    }

    override fun queryRoots(projection: Array<out String>?): Cursor {
        val result = MatrixCursor(projection ?: DEFAULT_ROOT_PROJECTION)
        val row = result.newRow()
        row.add(Root.COLUMN_ROOT_ID, ROOT_ID)
        row.add(Root.COLUMN_DOCUMENT_ID, ROOT_DOC_ID)
        row.add(
            Root.COLUMN_TITLE,
            context?.getString(R.string.workspaces_root_label) ?: "Agent Engine Workspaces"
        )
        row.add(Root.COLUMN_SUMMARY, workspacesDir.absolutePath)
        row.add(
            Root.COLUMN_FLAGS,
            Root.FLAG_SUPPORTS_CREATE or
                Root.FLAG_LOCAL_ONLY or
                Root.FLAG_SUPPORTS_IS_CHILD
        )
        row.add(Root.COLUMN_MIME_TYPES, "*/*")
        row.add(Root.COLUMN_ICON, R.mipmap.ic_launcher)
        row.add(Root.COLUMN_AVAILABLE_BYTES, workspacesDir.usableSpace)
        return result
    }

    override fun queryDocument(documentId: String, projection: Array<out String>?): Cursor {
        val result = MatrixCursor(projection ?: DEFAULT_DOCUMENT_PROJECTION)
        val file = getFileForDocId(documentId)
        includeFile(result, documentId, file)
        return result
    }

    override fun queryChildDocuments(
        parentDocumentId: String,
        projection: Array<out String>?,
        sortOrder: String?
    ): Cursor {
        val result = MatrixCursor(projection ?: DEFAULT_DOCUMENT_PROJECTION)
        val parent = getFileForDocId(parentDocumentId)
        val children = parent.listFiles() ?: emptyArray()
        children
            .sortedWith(compareBy<File> { !it.isDirectory }.thenBy(String.CASE_INSENSITIVE_ORDER) { it.name })
            .forEach { child ->
                includeFile(result, getDocIdForFile(child), child)
            }
        return result
    }

    override fun openDocument(
        documentId: String,
        mode: String,
        signal: CancellationSignal?
    ): ParcelFileDescriptor {
        val file = getFileForDocId(documentId)
        val accessMode = ParcelFileDescriptor.parseMode(mode)
        return ParcelFileDescriptor.open(file, accessMode)
    }

    override fun createDocument(
        parentDocumentId: String,
        mimeType: String,
        displayName: String
    ): String {
        val parent = getFileForDocId(parentDocumentId)
        if (!parent.isDirectory) {
            throw FileNotFoundException("Parent is not a directory: $parentDocumentId")
        }
        val sanitized = File(displayName).name
        if (sanitized.isBlank() || sanitized == "." || sanitized == "..") {
            throw IllegalArgumentException("Invalid display name: $displayName")
        }

        var target = File(parent, sanitized)
        var suffix = 1
        while (target.exists()) {
            target = File(parent, "${sanitized}_$suffix")
            suffix++
        }

        val created = if (mimeType == Document.MIME_TYPE_DIR) {
            target.mkdir()
        } else {
            try {
                target.createNewFile()
            } catch (e: IOException) {
                throw FileNotFoundException("Failed to create file ${target.absolutePath}: ${e.message}")
            }
        }
        if (!created) {
            throw FileNotFoundException("Could not create document: ${target.absolutePath}")
        }
        return getDocIdForFile(target)
    }

    override fun deleteDocument(documentId: String) {
        if (documentId == ROOT_DOC_ID) {
            throw IllegalArgumentException("Cannot delete workspaces root")
        }
        val file = getFileForDocId(documentId)
        if (!file.deleteRecursively()) {
            throw FileNotFoundException("Failed to delete $documentId")
        }
    }

    override fun renameDocument(documentId: String, displayName: String): String {
        if (documentId == ROOT_DOC_ID) {
            throw IllegalArgumentException("Cannot rename workspaces root")
        }
        val source = getFileForDocId(documentId)
        val parent = source.parentFile ?: throw FileNotFoundException("Missing parent for $documentId")
        val sanitized = File(displayName).name
        if (sanitized.isBlank() || sanitized == "." || sanitized == "..") {
            throw IllegalArgumentException("Invalid display name: $displayName")
        }
        val dest = File(parent, sanitized)
        if (dest.exists() || !source.renameTo(dest)) {
            throw FileNotFoundException("Failed to rename $documentId to $sanitized")
        }
        return getDocIdForFile(dest)
    }

    override fun isChildDocument(parentDocumentId: String, documentId: String): Boolean {
        val parent = getFileForDocId(parentDocumentId).canonicalFile
        val child = getFileForDocId(documentId).canonicalFile
        return child.path == parent.path || child.path.startsWith(parent.path + File.separator)
    }

    override fun getDocumentType(documentId: String): String {
        val file = getFileForDocId(documentId)
        return resolveMimeType(file)
    }

    private fun includeFile(result: MatrixCursor, docId: String, file: File) {
        var flags = 0
        if (file.isDirectory) {
            if (file.canWrite()) {
                flags = flags or Document.FLAG_DIR_SUPPORTS_CREATE
            }
        } else if (file.canWrite()) {
            flags = flags or Document.FLAG_SUPPORTS_WRITE
        }
        if (docId != ROOT_DOC_ID && file.parentFile?.canWrite() == true) {
            flags = flags or Document.FLAG_SUPPORTS_DELETE or Document.FLAG_SUPPORTS_RENAME
        }

        val row = result.newRow()
        row.add(Document.COLUMN_DOCUMENT_ID, docId)
        row.add(
            Document.COLUMN_DISPLAY_NAME,
            if (docId == ROOT_DOC_ID) "workspaces" else file.name
        )
        row.add(Document.COLUMN_SIZE, if (file.isFile) file.length() else 0L)
        row.add(Document.COLUMN_MIME_TYPE, resolveMimeType(file))
        row.add(Document.COLUMN_LAST_MODIFIED, file.lastModified())
        row.add(Document.COLUMN_FLAGS, flags)
    }

    private fun getFileForDocId(docId: String): File {
        if (docId == ROOT_DOC_ID) {
            if (!workspacesDir.exists()) workspacesDir.mkdirs()
            return workspacesDir
        }
        if (!docId.startsWith("$ROOT_DOC_ID/")) {
            throw FileNotFoundException("Invalid document ID: $docId")
        }
        val resolved = resolveSafeWorkspacePath(workspacesDir, docId)
            ?: throw SecurityException("Path traversal blocked for document ID: $docId")
        if (!resolved.exists()) {
            throw FileNotFoundException("Missing document: $docId")
        }
        return resolved
    }

    private fun getDocIdForFile(file: File): String {
        val rootCanonical = workspacesDir.canonicalFile
        val fileCanonical = file.canonicalFile
        if (fileCanonical.path == rootCanonical.path) {
            return ROOT_DOC_ID
        }
        val prefix = rootCanonical.path + File.separator
        if (!fileCanonical.path.startsWith(prefix)) {
            throw SecurityException("File outside workspaces root: ${fileCanonical.path}")
        }
        val relative = fileCanonical.path.removePrefix(prefix).replace(File.separatorChar, '/')
        return "$ROOT_DOC_ID/$relative"
    }

    private fun resolveMimeType(file: File): String {
        if (file.isDirectory) return Document.MIME_TYPE_DIR
        val ext = file.extension.lowercase()
        if (ext.isNotEmpty()) {
            MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)?.let { return it }
        }
        return "application/octet-stream"
    }
}

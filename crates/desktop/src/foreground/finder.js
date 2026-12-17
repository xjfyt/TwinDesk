// JXA, embedded in the desktop binary. NSWorkspace checks the foreground
// without sending Apple events to System Events or activating Finder.
ObjC.import('AppKit');

function frontApp() {
    return ObjC.unwrap($.NSWorkspace.sharedWorkspace.frontmostApplication.bundleIdentifier);
}

function reply(records) {
    const data = $.NSMutableData.data;
    for (const value of records) {
        data.appendData($(value).dataUsingEncoding($.NSUTF8StringEncoding));
        data.increaseLengthBy(1); // NUL, including after the last record
    }
    $.NSFileHandle.fileHandleWithStandardOutput.writeData(data);
}

function run(argv) {
    const id = 'com.apple.finder';
    const front = frontApp();
    if (!front) return reply(['invalid']);
    if (front !== id) return reply(['other']);
    try {
        const finder = Application(id);
        // Finder's insertion location respects the active tab and the desktop
        // even when other Finder windows are still open.
        const items = argv[0] === 'folder' ? [finder.insertionLocation()] : finder.selection();
        if (items.length > 10000) return reply(['limit']);
        const records = ['ok'];
        for (const item of items) {
            const url = $.NSURL.URLWithString(item.url());
            if (!url.isFileURL) return reply(['invalid']);
            records.push(ObjC.unwrap(url.path));
        }
        reply(frontApp() === id ? records : ['changed']);
    } catch (error) {
        const denied = [-1743, -1744, -10004].includes(error.errorNumber);
        reply([denied ? 'denied' : 'invalid']);
    }
}

// Read just the front tab of the selected running browser, not page content.
function run(argv) {
    const name = argv[0];
    const browser = {Safari: 'com.apple.Safari', Chrome: 'com.google.Chrome',
        Edge: 'com.microsoft.edgemac', Brave: 'com.brave.Browser'}[name];
    if (!browser) return 'null';
    const app = Application(browser);
    if (!app.running()) return 'null';
    const window = app.windows[0];
    const tab = name === 'Safari' ? window.currentTab : window.activeTab;
    return JSON.stringify(tab.url());
}

setup({ output: false });

(() => {
    const log = console.log.bind(console);
    const stringify = JSON.stringify;
    add_completion_callback((tests, status, _asserts, allowUncaught, singleTest) => {
        log("__WPT_RESULT__ " + stringify({
            harness: {
                status: status.status,
                message: String(status.message ?? ""),
                allowUncaught: Boolean(allowUncaught),
                singleTest: Boolean(singleTest),
            },
            tests: tests.map(test => ({
                name: String(test.name),
                status: test.status,
                message: String(test.message ?? ""),
            })),
        }));
    });
})();

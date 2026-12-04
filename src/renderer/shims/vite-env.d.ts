interface RisukoApp {
	trayWorker?: Worker;
	[key: string]: unknown;
}

interface Window {
	__app: RisukoApp;
}

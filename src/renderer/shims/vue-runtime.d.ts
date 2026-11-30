import "vue";

declare module "@vue/runtime-core" {
	interface ComponentCustomProperties {
		[key: string]: any;
		$router: any;
		$route: any;
		$msg: any;
		$t: (key: string, value?: any) => any;
	}
}

export {};

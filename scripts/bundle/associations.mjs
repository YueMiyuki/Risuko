export const URL_SCHEMES = [
	"risuko",
	"magnet",
	"thunder",
	"ed2k",
	"adc",
	"adcs",
	"dchub",
	"nmdc",
	"gnutella",
	"gnet",
	"g2",
];

export const FILE_ASSOCIATIONS = [
	{
		name: "BitTorrent file",
		progId: "Risuko.Torrent",
		uti: "org.bittorrent.torrent",
		extensions: ["torrent"],
		mimeTypes: ["application/x-bittorrent"],
	},
	{
		name: "Metalink file",
		progId: "Risuko.Metalink",
		uti: "org.metalinker.metalink",
		extensions: ["meta4", "metalink"],
		mimeTypes: ["application/metalink4+xml", "application/metalink+xml"],
	},
	{
		name: "NZB file",
		progId: "Risuko.NZB",
		uti: "org.newzbin.nzb",
		extensions: ["nzb"],
		mimeTypes: ["application/x-nzb"],
	},
];

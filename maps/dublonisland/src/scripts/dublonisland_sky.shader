// Sunny South Pacific blue sky shader for Dublon Island.
// Uses 6 original cubemap faces under textures/dublonisland/sky_env/sky_{ft,bk,lf,rt,up,dn}.png
// plus a gentle drifting sunlit trade-wind cloud layer.

textures/dublonisland/tropical_sky
{
	qer_editorimage textures/dublonisland/sky_env/sky_up.png
	surfaceparm noimpact
	surfaceparm nolightmap
	surfaceparm sky
	q3map_sun 1.0 0.96 0.88 180 327 57
	skyparms textures/dublonisland/sky_env/sky 512 -
	{
		map textures/dublonisland/sky_env/clouds.png
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		tcMod scale 2 2
		tcMod scroll 0.004 0.002
		rgbGen identityLighting
	}
}

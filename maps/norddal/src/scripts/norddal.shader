textures/norddal/polar_night
{
    qer_editorimage textures/norddal/night_bk.png
    surfaceparm sky
    surfaceparm noimpact
    surfaceparm nolightmap
    skyparms textures/norddal/night 512 -
}

textures/norddal/pane
{
    qer_editorimage textures/norddal/pane.png
    surfaceparm glass
    surfaceparm trans
    {
        map textures/norddal/pane.png
        blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
        rgbGen identity
    }
}

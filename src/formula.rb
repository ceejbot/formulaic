class {{package}} < Formula
    desc {{ description | ruby_string }}
    homepage {{ homepage | ruby_string }}
    version {{ version | ruby_string }}
    license {{ license | ruby_string }}

{%- for asset in assets %}
    if OS.{{asset.os}}? && Hardware::CPU.{{asset.cpu}}?
        url    {{ asset.url | ruby_string }}{{using_strategy}}
        sha256 {{ asset.sha256 | ruby_string }}
    end
{%- endfor %}

    def install
{%- for exe in executables %}
        bin.install {{ exe }}
{%- endfor %}

        doc_files = Dir["README.*", "readme.*", "LICENSE", "LICENSE.*", "CHANGELOG.*"]
        leftover_contents = Dir["*"] - doc_files
        pkgshare.install(*leftover_contents) unless leftover_contents.empty?
    end
{%- if caveats %}

    def caveats
        {{ caveats | ruby_string }}
    end
{%- endif %}
end

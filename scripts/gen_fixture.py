import os, shutil
root = os.path.join("D:\\", "tmp", "bigproj")
if os.path.exists(root):
    shutil.rmtree(root)
java_dir = os.path.join(root, "src", "main", "java", "com", "lz", "dao")
xml_dir = os.path.join(root, "src", "main", "resources", "mapper")
noise = os.path.join(root, "src", "main", "java", "com", "lz", "service")
os.makedirs(java_dir)
os.makedirs(xml_dir)
os.makedirs(noise)

for i in range(1500):
    with open(os.path.join(noise, "Service%d.java" % i), "w", encoding="utf-8") as f:
        f.write("package com.lz.service;\npublic class Service%d { public void run() {} }\n" % i)

N = 120
for i in range(N):
    name = "Mapper%d" % i
    ns = "com.lz.dao." + name
    with open(os.path.join(java_dir, name + ".java"), "w", encoding="utf-8") as f:
        f.write(
            "package com.lz.dao;\n\n"
            "import org.apache.ibatis.annotations.Param;\n\n"
            "/**\n * Mapper %d.\n */\n"
            "public interface %s {\n\n"
            "    int insertOne(%s entity);\n\n"
            "    %s selectById(@Param(\"id\") Long id);\n\n"
            "    java.util.List<%s> selectByPage(@Param(\"offset\") int offset);\n"
            "}\n" % (i, name, name, name, name)
        )
    with open(os.path.join(xml_dir, name + ".xml"), "w", encoding="utf-8") as f:
        f.write(
            '<?xml version="1.0" encoding="UTF-8" ?>\n'
            '<!DOCTYPE mapper PUBLIC "-//mybatis.org//DTD Mapper 3.0//EN" '
            '"http://mybatis.org/dtd/mybatis-3-mapper.dtd">\n'
            '<mapper namespace="%s">\n'
            '    <resultMap id="BaseResultMap" type="%s">\n'
            '        <id column="id" property="id" jdbcType="BIGINT"/>\n'
            '    </resultMap>\n\n'
            '    <insert id="insertOne" parameterType="%s">\n'
            '        insert into t_%d (id) values (#{id})\n'
            '    </insert>\n\n'
            '    <select id="selectById" resultMap="BaseResultMap">\n'
            '        select * from t_%d where id = #{id}\n'
            '    </select>\n\n'
            '    <select id="selectByPage" resultMap="BaseResultMap">\n'
            '        select * from t_%d limit #{offset}, 20\n'
            '    </select>\n'
            '</mapper>\n' % (ns, ns, ns, i, i, i)
        )
print("generated", N, "mappers under", root)
